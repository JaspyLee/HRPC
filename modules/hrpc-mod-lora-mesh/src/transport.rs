//! Zero-C-dependency radio transports: TCP (`:4403`), Unix raw serial (`stty` + `poll`), and Mock.

use crate::proto::{
    decode_from_radio, encode_mock_config_complete, encode_mock_incoming_packet,
    encode_mock_my_info, encode_mock_node_info, frame_encode, FromRadioEvent, PORT_TEXT_MESSAGE,
};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

pub trait RadioTransport: Send {
    fn send_frame(&mut self, payload: &[u8]) -> Result<(), String>;
    fn recv_bytes(&mut self, buf: &mut [u8]) -> Result<usize, String>;
    fn endpoint_label(&self) -> String;
}

/// Cross-platform TCP stream transport (Meshtastic Wi-Fi TCP `:4403` or `meshtasticd`).
pub struct TcpRadioTransport {
    stream: TcpStream,
    label: String,
}

impl TcpRadioTransport {
    pub fn connect(endpoint: &str) -> Result<Self, String> {
        let addr_str = if endpoint.contains(':') {
            endpoint.to_string()
        } else {
            format!("{endpoint}:4403")
        };
        let addrs: Vec<SocketAddr> = addr_str
            .to_socket_addrs()
            .map_err(|e| format!("resolve '{addr_str}': {e}"))?
            .collect();
        let addr = *addrs
            .first()
            .ok_or_else(|| format!("no address resolved for '{addr_str}'"))?;
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3))
            .map_err(|e| format!("connect TCP '{addr_str}': {e}"))?;
        let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_nodelay(true);
        Ok(Self {
            stream,
            label: format!("tcp://{addr_str}"),
        })
    }
}

impl RadioTransport for TcpRadioTransport {
    fn send_frame(&mut self, payload: &[u8]) -> Result<(), String> {
        let wire = frame_encode(payload)?;
        self.stream
            .write_all(&wire)
            .map_err(|e| format!("TCP write failed: {e}"))?;
        self.stream
            .flush()
            .map_err(|e| format!("TCP flush failed: {e}"))
    }

    fn recv_bytes(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        match self.stream.read(buf) {
            Ok(0) => Err("TCP radio connection closed by peer".into()),
            Ok(n) => Ok(n),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                Ok(0)
            }
            Err(e) => Err(format!("TCP read failed: {e}")),
        }
    }

    fn endpoint_label(&self) -> String {
        self.label.clone()
    }
}

/// Scans host for likely USB-serial LoRa radio ports (Espressif / Station G3 / CP210x / CDC ACM).
pub fn probe_serial_ports() -> Vec<String> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut found = Vec::new();
    #[cfg(unix)]
    {
        if let Ok(entries) = std::fs::read_dir("/dev/serial/by-id") {
            let mut by_id: Vec<String> = entries
                .flatten()
                .map(|e| e.path().to_string_lossy().into_owned())
                .collect();
            by_id.sort_by_key(|p| {
                let low = p.to_ascii_lowercase();
                let preferred = low.contains("espressif")
                    || low.contains("esp32")
                    || low.contains("station")
                    || low.contains("cp210")
                    || low.contains("ch34")
                    || low.contains("jtag");
                (!preferred, p.clone())
            });
            found.extend(by_id);
        }
        for prefix in ["/dev/ttyACM", "/dev/ttyUSB"] {
            for idx in 0..8 {
                let p = format!("{prefix}{idx}");
                if std::path::Path::new(&p).exists() {
                    found.push(p);
                }
            }
        }
    }
    found
}

#[cfg(unix)]
pub struct UnixSerialTransport {
    file: std::fs::File,
    label: String,
}

#[cfg(unix)]
impl UnixSerialTransport {
    pub fn open(endpoint: &str) -> Result<Self, String> {
        let port = if endpoint.trim().is_empty() || endpoint.eq_ignore_ascii_case("auto") {
            probe_serial_ports()
                .into_iter()
                .next()
                .ok_or_else(|| "no USB serial radio port found (/dev/ttyACM*, /dev/ttyUSB*)".to_string())?
        } else {
            endpoint.trim().to_string()
        };

        // Configure raw 115200 8N1 using stty (zero C serial crate deps, static musl safe).
        let mut stty = std::process::Command::new("stty");
        let args = if cfg!(target_os = "macos") {
            vec![
                "-f",
                port.as_str(),
                "115200",
                "cs8",
                "-cstopb",
                "-parenb",
                "raw",
                "-echo",
                "-ixon",
                "-ixoff",
                "-crtscts",
            ]
        } else {
            vec![
                "-F",
                port.as_str(),
                "115200",
                "cs8",
                "-cstopb",
                "-parenb",
                "raw",
                "-echo",
                "-ixon",
                "-ixoff",
                "-crtscts",
                "-hupcl",
            ]
        };
        let status = stty
            .args(args)
            .status()
            .map_err(|e| format!("stty failed on {port}: {e}"))?;
        if !status.success() {
            return Err(format!("stty exited with {status} on {port}"));
        }

        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&port)
            .map_err(|e| format!("open serial '{port}': {e}"))?;
        Ok(Self {
            file,
            label: format!("serial://{port}"),
        })
    }
}

#[cfg(unix)]
impl RadioTransport for UnixSerialTransport {
    fn send_frame(&mut self, payload: &[u8]) -> Result<(), String> {
        let wire = frame_encode(payload)?;
        self.file
            .write_all(&wire)
            .map_err(|e| format!("serial write failed: {e}"))?;
        self.file
            .flush()
            .map_err(|e| format!("serial flush failed: {e}"))
    }

    fn recv_bytes(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        use std::os::unix::io::AsRawFd;
        #[repr(C)]
        struct PollFd {
            fd: i32,
            events: i16,
            revents: i16,
        }
        unsafe extern "C" {
            fn poll(fds: *mut PollFd, nfds: usize, timeout: i32) -> i32;
        }
        const POLLIN: i16 = 0x0001;
        const POLLERR: i16 = 0x0008;
        const POLLHUP: i16 = 0x0010;

        let mut pfd = PollFd {
            fd: self.file.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        };
        let rc = unsafe { poll(&mut pfd, 1, 250) };
        if rc < 0 {
            return Err("serial poll error".into());
        }
        if rc == 0 {
            return Ok(0);
        }
        if (pfd.revents & (POLLERR | POLLHUP)) != 0 && (pfd.revents & POLLIN) == 0 {
            return Err("serial radio disconnected".into());
        }
        match self.file.read(buf) {
            Ok(0) => Ok(0),
            Ok(n) => Ok(n),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) =>
            {
                Ok(0)
            }
            Err(e) => Err(format!("serial read failed: {e}")),
        }
    }

    fn endpoint_label(&self) -> String {
        self.label.clone()
    }
}

/// Deterministic loopback mock provider for tests & offline UI development.
pub struct MockRadioTransport {
    rx_queue: VecDeque<u8>,
    tx_count: u32,
}

impl MockRadioTransport {
    pub fn new() -> Self {
        let mut q = VecDeque::new();
        let initial_frames = [
            encode_mock_my_info(0xA1B2_C3D4, 1),
            encode_mock_node_info(0xA1B2_C3D4, "Station G3 Base", "G3BS", 0.0, 101, 4.2, 1.1, 0),
            encode_mock_node_info(0x1234_5678, "Field Relay", "FRLY", 7.5, 84, 5.1, 0.8, 1),
            encode_mock_incoming_packet(
                0x1234_5678,
                0xFFFF_FFFF,
                PORT_TEXT_MESSAGE,
                b"Mesh check-in OK",
                0x1001,
                8.2,
                -68,
            ),
            encode_mock_config_complete(1),
        ];
        for f in initial_frames {
            if let Ok(framed) = frame_encode(&f) {
                q.extend(framed);
            }
        }
        Self {
            rx_queue: q,
            tx_count: 0,
        }
    }
}

impl Default for MockRadioTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl RadioTransport for MockRadioTransport {
    fn send_frame(&mut self, payload: &[u8]) -> Result<(), String> {
        self.tx_count += 1;
        // Echo text packets back into rx_queue for deterministic test verification.
        if let Ok(FromRadioEvent::Packet(p)) = decode_from_radio(payload)
            && p.portnum == PORT_TEXT_MESSAGE
            && let Ok(framed) = frame_encode(&encode_mock_incoming_packet(
                0x1234_5678,
                0xA1B2_C3D4,
                PORT_TEXT_MESSAGE,
                &p.payload,
                0x2000 + self.tx_count,
                9.0,
                -62,
            ))
        {
            self.rx_queue.extend(framed);
        }
        Ok(())
    }

    fn recv_bytes(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        if self.rx_queue.is_empty() {
            std::thread::sleep(Duration::from_millis(80));
            return Ok(0);
        }
        let n = buf.len().min(self.rx_queue.len());
        for slot in &mut buf[..n] {
            *slot = self.rx_queue.pop_front().unwrap();
        }
        Ok(n)
    }

    fn endpoint_label(&self) -> String {
        "mock://station-g3".to_string()
    }
}

pub fn open_transport(transport: &str, endpoint: &str) -> Result<Box<dyn RadioTransport>, String> {
    match transport.trim().to_ascii_lowercase().as_str() {
        "mock" => Ok(Box::new(MockRadioTransport::new())),
        "tcp" | "local_daemon" => Ok(Box::new(TcpRadioTransport::connect(endpoint)?)),
        "serial" => {
            #[cfg(unix)]
            {
                Ok(Box::new(UnixSerialTransport::open(endpoint)?))
            }
            #[cfg(not(unix))]
            {
                let _ = endpoint;
                Err("USB serial transport is currently implemented on Unix hosts (e.g. hrpc-rpi). Use transport='tcp' (<ip>:4403) on Windows.".into())
            }
        }
        other => Err(format!(
            "unsupported lora_mesh transport '{other}' (use serial | tcp | local_daemon | mock)"
        )),
    }
}

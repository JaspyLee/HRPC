//! Pure-Rust version comparison and vendor URL helpers for OEM update providers.

use std::cmp::Ordering;

/// Extracts leading dotted numeric components from a version string
/// (e.g. `"v4.1.12"` -> `[4, 1, 12]`, `"1.40.1"` -> `[1, 40, 1]`, `"3854"` -> `[3854]`,
/// `"620.85.02-1.fc43"` -> `[620, 85, 2]`).
pub fn extract_numeric_parts(raw: &str) -> Vec<u64> {
    let trimmed = raw
        .trim()
        .trim_start_matches(['v', 'V'])
        .trim_start_matches("BIOS ")
        .trim_start_matches("bios ");
    let mut parts = Vec::new();
    for seg in trimmed.split('.') {
        let digits: String = seg.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            break;
        }
        if let Ok(n) = digits.parse::<u64>() {
            parts.push(n);
        } else {
            break;
        }
        // Stop once a segment had a non-digit suffix (e.g. "02-1" or "12rc1").
        if digits.len() < seg.len() {
            break;
        }
    }
    parts
}

/// Compares two version strings numerically when both have numeric parts,
/// normalizing trailing zeroes (`"1.2"` == `"1.2.0"`). Falls back to ASCII comparison.
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let pa = extract_numeric_parts(a);
    let pb = extract_numeric_parts(b);
    if !pa.is_empty() && !pb.is_empty() {
        let max_len = pa.len().max(pb.len());
        for i in 0..max_len {
            let va = *pa.get(i).unwrap_or(&0);
            let vb = *pb.get(i).unwrap_or(&0);
            match va.cmp(&vb) {
                Ordering::Equal => continue,
                ord => return ord,
            }
        }
        return Ordering::Equal;
    }
    a.trim()
        .to_ascii_lowercase()
        .cmp(&b.trim().to_ascii_lowercase())
}

/// Parses `(model_short, bios_num)` from ASUS BIOS strings or board names.
/// Matches `hrpc-mod-x3d-hw::hardware::updates::parse_bios_and_model`:
/// - `("RC72LA.313", "ROG Ally X RC72LA")` -> `("RC72LA", "313")`
/// - `("GZ302EA.314", "ROG Flow Z13 GZ302EA_GZ302EA")` -> `("GZ302EA", "314")`
/// - `("3854", "ROG STRIX B650E-I GAMING WIFI")` -> `("ROG STRIX B650E-I GAMING WIFI", "3854")`
pub fn parse_asus_bios_and_model(bios_version: &str, model_fallback: &str) -> (String, String) {
    let trimmed = bios_version.trim();
    if let Some((m, b)) = trimmed.split_once('.') {
        let model = m.trim().to_string();
        let bios = b.trim().to_string();
        if !model.is_empty() {
            return (model, bios);
        }
    }
    let short = model_fallback
        .rsplit_once('_')
        .map(|(a, _)| a)
        .unwrap_or(model_fallback)
        .trim()
        .to_string();
    let bios = if !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_digit()) {
        trimmed.to_string()
    } else {
        String::new()
    };
    (short, bios)
}

/// Minimal URL encoder for model names in query parameters.
pub fn encode_query_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 8);
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push_str(&format!("{b:02X}"));
        }
    }
    out
}

/// Builds `(api_url, support_page_url)` for official ASUS BIOS JSON queries.
pub fn asus_bios_endpoint(model_short: &str, model_full: &str) -> Option<(String, String)> {
    let model = model_short.trim();
    if model.is_empty() {
        return None;
    }
    let enc = encode_query_component(model);
    if model.contains(' ') {
        let slug = model.to_ascii_lowercase().replace(' ', "-");
        Some((
            format!(
                "https://www.asus.com/support/api/product.asmx/GetPDBIOS?website=global&model={enc}&cpu=&pdhashedid="
            ),
            format!("https://rog.asus.com/motherboards/{slug}/helpdesk_bios/"),
        ))
    } else {
        let upper = format!("{model_full} {model}").to_ascii_uppercase();
        let is_rog = upper.contains("ROG")
            || upper.starts_with("GZ")
            || upper.contains(" GZ")
            || upper.contains("RC7")
            || upper.contains("GA4")
            || upper.contains("GA6")
            || upper.contains("GU6")
            || upper.contains("GX6");
        let rog_param = if is_rog { "&systemCode=rog" } else { "" };
        let support = if is_rog {
            format!("https://rog.asus.com/support/product/{enc}/helpdesk_bios/")
        } else {
            format!("https://www.asus.com/supportonly/{enc}/helpdesk_bios/")
        };
        Some((
            format!(
                "https://rog.asus.com/support/webapi/product/GetPDBIOS?website=global&model={enc}&cpu={enc}{rog_param}"
            ),
            support,
        ))
    }
}

/// Best-effort official Dell Support drivers page URL for Precision/Latitude/OptiPlex/XPS models.
pub fn dell_support_url(model: &str) -> Option<String> {
    let lower = model.to_ascii_lowercase();
    if !lower.contains("dell")
        && !lower.contains("precision")
        && !lower.contains("latitude")
        && !lower.contains("optiplex")
        && !lower.contains("xps")
    {
        return None;
    }

    // Extract e.g. "Precision Tower 3430" -> "precision-3430-workstation"
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    let num = tokens
        .iter()
        .find(|t| t.len() == 4 && t.chars().all(|c| c.is_ascii_digit()));

    if lower.contains("precision")
        && let Some(model_num) = num
    {
        return Some(format!(
            "https://www.dell.com/support/home/en-us/product-support/product/precision-{model_num}-workstation/drivers"
        ));
    }
    if lower.contains("latitude")
        && let Some(model_num) = num
    {
        return Some(format!(
            "https://www.dell.com/support/home/en-us/product-support/product/latitude-{model_num}/drivers"
        ));
    }
    if lower.contains("optiplex")
        && let Some(model_num) = num
    {
        return Some(format!(
            "https://www.dell.com/support/home/en-us/product-support/product/optiplex-{model_num}/drivers"
        ));
    }
    Some("https://www.dell.com/support/home/en-us/products".into())
}

/// Maps NVIDIA desktop/mobile GPU model names to `(psid, pfid)` for NVIDIA's official
/// Windows `AjaxDriverService` WHQL DCH lookup.
pub fn nvidia_windows_ids(gpu_name: &str) -> (u32, u32) {
    let u = gpu_name.to_ascii_uppercase();
    if u.contains("RTX 50") {
        (131, 1066)
    } else if u.contains("RTX 40") {
        (127, 1010)
    } else if u.contains("RTX 30") {
        (120, 935)
    } else if u.contains("RTX 20") {
        (107, 895)
    } else {
        (131, 1066)
    }
}

/// Filters out vendor bloatware/companion installers we never want to advertise.
pub fn is_bloatware_title(title: &str) -> bool {
    const SKIP_SUBSTRS: &[&str] = &[
        "armoury crate",
        "aura creator",
        "aura wallpaper",
        "myasus",
        "smart display control",
        "virtual pet",
        "virtual assistant",
        "rog live service",
    ];
    let lower = title.to_ascii_lowercase();
    SKIP_SUBSTRS.iter().any(|s| lower.contains(s))
}

/// Generates a stable normalized item ID for dismissal & dedup tracking.
pub fn make_item_id(provider: &str, title: &str) -> String {
    let mut slug = String::with_capacity(provider.len() + title.len() + 2);
    slug.push_str(provider);
    slug.push(':');
    let mut last_dash = false;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    slug.trim_matches('-').to_string()
}

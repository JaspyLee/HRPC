import Foundation
#if canImport(FoundationModels)
import FoundationModels
#endif

struct FmRequest: Decodable {
    let mode: String?
    let prompt: String
    let target_lang: String?
    let max_chars: Int?
}

struct FmResponse: Encodable {
    let ok: Bool
    let availability: String
    let mode: String
    let content: String
    let latency_ms: Int
    let error: String?
}

func emit(_ resp: FmResponse) {
    let enc = JSONEncoder()
    if let data = try? enc.encode(resp), let s = String(data: data, encoding: .utf8) {
        print(s)
    }
}

@main
struct HrpcAppleFmCli {
    static func main() async {
        let t0 = Date()
        let stdinData = FileHandle.standardInput.readDataToEndOfFile()
        guard let req = try? JSONDecoder().decode(FmRequest.self, from: stdinData) else {
            emit(FmResponse(
                ok: false,
                availability: "unknown",
                mode: "ask",
                content: "",
                latency_ms: 0,
                error: "invalid JSON request on stdin"
            ))
            exit(1)
        }
        let mode = (req.mode ?? "ask").lowercased()
        let maxChars = req.max_chars ?? 195

        #if canImport(FoundationModels)
        let model = SystemLanguageModel.default
        let availDesc = String(describing: model.availability)
        guard case .available = model.availability else {
            emit(FmResponse(
                ok: false,
                availability: availDesc,
                mode: mode,
                content: "",
                latency_ms: Int(Date().timeIntervalSince(t0) * 1000.0),
                error: "Apple Foundation Models unavailable: \(availDesc)"
            ))
            exit(2)
        }

        let instructions: String
        switch mode {
        case "brief":
            instructions = "Summarize the fleet telemetry in 1-2 short plain-English sentences strictly under \(maxChars) characters. Cover online/offline node counts, total watts, pending updates, and any anomalies. Do NOT echo raw HRPC_KB headers or key=value syntax."
        case "translate":
            let lang = req.target_lang ?? "English"
            instructions = "Translate the input accurately into \(lang). Preserve model names, trigger words, sampler names, and numbers verbatim. Output only the translation."
        default:
            instructions = "Be concise, factual, and preserve all numbers and units verbatim."
        }

        do {
            let session = LanguageModelSession(instructions: instructions)
            let resp = try await session.respond(to: req.prompt)
            var text = resp.content.trimmingCharacters(in: .whitespacesAndNewlines)
            if mode == "brief" && text.count > maxChars {
                text = String(text.prefix(maxChars))
            }
            emit(FmResponse(
                ok: true,
                availability: "available",
                mode: mode,
                content: text,
                latency_ms: Int(Date().timeIntervalSince(t0) * 1000.0),
                error: nil
            ))
        } catch {
            emit(FmResponse(
                ok: false,
                availability: "available",
                mode: mode,
                content: "",
                latency_ms: Int(Date().timeIntervalSince(t0) * 1000.0),
                error: error.localizedDescription
            ))
            exit(3)
        }
        #else
        emit(FmResponse(
            ok: false,
            availability: "unsupported",
            mode: mode,
            content: "",
            latency_ms: Int(Date().timeIntervalSince(t0) * 1000.0),
            error: "FoundationModels framework not available at compile time"
        ))
        exit(2)
        #endif
    }
}

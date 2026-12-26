import Foundation

enum DrivePath {
    static func linkedID(_ url: URL) -> String? {
        let parts = url.pathComponents
        guard url.scheme == "pacific", url.host == "open", parts.count == 3, parts[1] == "drive",
              parts[2].range(of: "^[A-Za-z0-9_-]{1,128}$", options: .regularExpression) != nil else { return nil }
        return parts[2]
    }

    static func child(_ name: String, in parent: String) -> String {
        parent.isEmpty ? name : parent + "/" + name
    }

    static func valid(_ path: String) -> Bool {
        guard path.unicodeScalars.count <= 1024, path.range(of: "^[A-Za-z]:(/|$)", options: .regularExpression) == nil else { return false }
        return path.components(separatedBy: "/").allSatisfy {
            $0.unicodeScalars.count <= 255 && !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty &&
            $0 != "." && $0 != ".." && !$0.contains("\\") && $0.rangeOfCharacter(from: .controlCharacters) == nil
        }
    }

    static func folder(project: String?, space: String?, delegated: Bool) -> String {
        // Match engine::drive::segment, including its 96-byte UTF-8 limit.
        func component(_ value: String, fallback: String) -> String {
            let reserved = CharacterSet(charactersIn: "/\\:*?\"<>|")
            var name = ""
            for scalar in value.unicodeScalars {
                let replacement: Unicode.Scalar = scalar.properties.generalCategory == .control || reserved.contains(scalar) ? "-" : scalar
                guard name.utf8.count + replacement.utf8.count <= 96 else { break }
                name.unicodeScalars.append(replacement)
            }
            let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines.union(CharacterSet(charactersIn: ".")))
            return trimmed.isEmpty ? fallback : trimmed
        }
        guard let project else { return "Threads" }
        let base = "Projects/\(component(project, fallback: "Project"))"
        guard let space else { return base + "/threads" }
        let folder = base + "/spaces/\(component(space, fallback: "Space"))"
        return delegated ? folder + "/threads" : folder
    }

    // Keep ancestors in the navigation stack even when opening a search result.
    static func ancestors(_ path: String) -> [String] {
        var paths: [String] = []
        for name in path.split(separator: "/") {
            paths.append(child(String(name), in: paths.last ?? ""))
        }
        return paths
    }
}

// Preserve the server's revision type when guarding writes, moves and deletes.
enum DriveRevision: Decodable, Equatable {
    case number(Int64)
    case string(String)

    init(from decoder: Decoder) throws {
        let value = try decoder.singleValueContainer()
        if let number = try? value.decode(Int64.self) { self = .number(number) }
        else { self = .string(try value.decode(String.self)) }
    }

    var value: Any {
        switch self {
        case .number(let number): number
        case .string(let string): string
        }
    }
}

struct DriveEntry: Decodable, Identifiable {
    let id: String
    let path: String
    let name: String
    let dir: Bool?
    let size: Int64?
    let rev: DriveRevision
    let updatedAt: Int64
    let text: String?
    let base64: String?
    let mime: String?

    var guarded: [String: Any] { ["path": path, "rev": rev.value] }

    var bytes: Data? {
        if let text { return Data(text.utf8) }
        return base64.flatMap { Data(base64Encoded: $0) }
    }

    var link: String { "pacific://open/drive/\(id)" }
    var reference: String {
        let label = path.replacingOccurrences(of: "[", with: "\\[").replacingOccurrences(of: "]", with: "\\]")
        return "[\(label)](\(link))"
    }
}

struct DriveListing: Decodable { let entries: [DriveEntry] }

enum DriveWrite {
    // Edge caps the full JSON body at 8 MiB. Avoid buffering larger binary imports.
    static let maxRequestBytes = 8 * 1024 * 1024

    struct TooLarge: LocalizedError {
        var errorDescription: String? { "Drive requests can contain up to 8 MiB, including the encoded file and its details." }
    }

    static func text(_ value: String, path: String, original: DriveEntry?, threadID: String?, requestID: String) -> [String: Any] {
        var body: [String: Any] = ["path": path, "text": value, "requestId": requestID]
        if original?.path == path { body["rev"] = original?.rev.value }
        body["mime"] = original?.mime
        body["threadId"] = threadID
        return body
    }

    static func isConflict(_ message: String) -> Bool {
        let text = message.lowercased()
        return ["409", "conflict", "already exists", "revision mismatch", "stale revision",
                "revision changed", "supply the current revision", "a directory exists here"].contains(where: text.contains)
    }
}

struct AutomationTrigger: Codable, Equatable {
    enum Kind: String, Codable { case manual, schedule, webhook }
    let type: Kind
    var cron: String?
    var timezone: String?
}

struct Automation: Decodable, Identifiable {
    enum Mode: String, Decodable { case new, standing, existing }
    var id = ""
    var name = ""
    var prompt = ""
    var projectId: String?
    var spaceId: String?
    var deviceId: String?
    var harness: String?
    var model: String?
    var threadMode: Mode = .new
    var threadId: String?
    var enabled = true
    var triggers = [AutomationTrigger(type: .manual)]
    var nextRunAt: Int64?
    var lastRunAt: Int64?
    var createdAt: Int64?
    var updatedAt: Int64?

    var canSave: Bool {
        func filled(_ s: String?) -> Bool { s?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false }
        return filled(name) && filled(prompt) && !triggers.isEmpty &&
            (threadMode != .existing || filled(threadId)) &&
            triggers.allSatisfy { $0.type != .schedule || (filled($0.cron) && filled($0.timezone)) }
    }

    func body(requestID: String) throws -> [String: Any] {
        var body: [String: Any] = [
            "name": name.trimmingCharacters(in: .whitespacesAndNewlines),
            "prompt": prompt, "enabled": enabled, "threadMode": threadMode.rawValue,
            "triggers": try JSONSerialization.jsonObject(with: JSONEncoder().encode(triggers))
        ]
        if id.isEmpty { body["requestId"] = requestID } else { body["id"] = id }
        // Explicit null clears an old selection in a partial update.
        for (key, value) in [
            ("projectId", projectId), ("spaceId", spaceId), ("deviceId", deviceId ?? "cloud"),
            ("threadId", threadMode == .new ? nil : threadId), ("harness", harness), ("model", model)
        ] {
            if let value, !value.isEmpty { body[key] = value }
            else if !id.isEmpty { body[key] = NSNull() }
        }
        return body
    }
}

struct AutomationRun: Decodable, Identifiable {
    let id: String
    let automationId: String
    let status: String
    let threadId: String?
    let createdAt: Int64
    let error: String?
    let trigger: String?
    var cancellable: Bool { status == "queued" || status == "running" }
}

struct AutomationList: Decodable { let automations: [Automation] }
struct AutomationResult: Decodable { let automation: Automation; let webhookUrl: String? }
struct RunResult: Decodable { let run: AutomationRun }
struct RunHistory: Decodable { let runs: [AutomationRun] }
struct WorkspaceAck: Decodable { let ok: Bool }

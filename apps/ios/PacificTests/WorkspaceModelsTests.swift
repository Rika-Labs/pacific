import XCTest
@testable import Pacific

final class WorkspaceModelsTests: XCTestCase {
    private func decode<T: Decodable>(_ type: T.Type, _ json: String) throws -> T {
        try JSONDecoder().decode(type, from: Data(json.utf8))
    }

    func testDriveDefaultsAndAncestors() {
        XCTAssertEqual(DrivePath.folder(project: nil, space: nil, delegated: false), "Threads")
        XCTAssertEqual(DrivePath.folder(project: "App", space: nil, delegated: false), "Projects/App/threads")
        XCTAssertEqual(DrivePath.folder(project: "App", space: "QA", delegated: false), "Projects/App/spaces/QA")
        let path = DrivePath.folder(project: "App", space: "QA", delegated: true)
        XCTAssertEqual(path, "Projects/App/spaces/QA/threads")
        XCTAssertEqual(DrivePath.ancestors(path), ["Projects", "Projects/App", "Projects/App/spaces", "Projects/App/spaces/QA", path])
        XCTAssertEqual(DrivePath.ancestors(""), [])
        XCTAssertEqual(DrivePath.child("a.md", in: ""), "a.md")
    }

    func testDriveSegmentsMatchEngine() {
        let prefix = String(repeating: "海", count: 32)
        XCTAssertEqual(DrivePath.folder(project: " .a:b?c. ", space: prefix + "z", delegated: false), "Projects/a-b-c/spaces/\(prefix)")
        XCTAssertEqual(DrivePath.folder(project: "..", space: "QA*2026", delegated: true), "Projects/Project/spaces/QA-2026/threads")
    }

    func testPermanentLinkUsesIDOnly() throws {
        for (link, expected) in [
            ("pacific://open/drive/stable_1-2", "stable_1-2"),
            ("pacific://open/drive/path/name", nil),
            ("pacific://open/drive/path%2Fname", nil),
            ("pacific://open/chat/chat-id", nil),
            ("https://open/drive/stable_1-2", nil),
        ] {
            let url = try XCTUnwrap(URL(string: link))
            XCTAssertEqual(DrivePath.linkedID(url), expected)
        }
    }

    func testDriveRelativePaths() {
        for invalid in ["C:/file", String(repeating: "a", count: 256), "", "/", "a/", "/a", "../x", "a/./b", "a//b", "a\\b", "a\nb"] {
            XCTAssertFalse(DrivePath.valid(invalid))
        }
        XCTAssertTrue(DrivePath.valid("QA/Notes 1.txt"))
        XCTAssertEqual(DrivePath.folder(project: "Org/App", space: "..", delegated: false), "Projects/Org-App/spaces/Space")
    }

    func testDriveRevisionIsGuardedOnlyForOverwrite() throws {
        let entry = try decode(DriveEntry.self, #"{"id":"a-1","name":"a","path":"a","text":"🔵","mime":"text/plain","rev":7,"updatedAt":1800000000000}"#)
        let update = DriveWrite.text("b", path: "a", original: entry, threadID: "t", requestID: "r")
        XCTAssertEqual(update["rev"] as? Int64, 7)
        XCTAssertEqual(update["threadId"] as? String, "t")
        XCTAssertEqual(update["mime"] as? String, "text/plain")
        XCTAssertEqual(entry.bytes, Data("🔵".utf8))
        XCTAssertEqual(entry.link, "pacific://open/drive/a-1")
        XCTAssertEqual(entry.reference, "[a](pacific://open/drive/a-1)")
        let copy = DriveWrite.text("b", path: "new", original: entry, threadID: nil, requestID: "r")
        XCTAssertNil(copy["rev"])
        XCTAssertNil(copy["threadId"])
        let create = DriveWrite.text("", path: "empty", original: nil, threadID: nil, requestID: "r")
        XCTAssertNil(create["rev"])
        XCTAssertEqual(create["text"] as? String, "")
        XCTAssertTrue(DriveWrite.isConflict("HTTP 409"))
        XCTAssertTrue(DriveWrite.isConflict("Revision mismatch"))
        XCTAssertTrue(DriveWrite.isConflict("Revision changed. Refresh before retrying."))
        XCTAssertTrue(DriveWrite.isConflict("Supply the current revision to replace this file."))
        XCTAssertFalse(DriveWrite.isConflict("no connectivity"))
    }

    func testDriveStringRevisionAndBinaryResponse() throws {
        let list = try decode(DriveListing.self, #"{"entries":[{"id":"i","path":"m","name":"m","dir":false,"size":3,"rev":"version","updatedAt":1,"base64":"AQID"}]}"#)
        let entry = try XCTUnwrap(list.entries.first)
        XCTAssertEqual(entry.guarded["rev"] as? String, "version")
        XCTAssertEqual(entry.bytes, Data([1, 2, 3]))
        XCTAssertThrowsError(try decode(DriveEntry.self, #"{"id":"i","name":"a","path":"a","updatedAt":1}"#))
    }

    func testAutomationDefaultsAndTriggerPayloads() throws {
        var draft = Automation(name: "Daily", prompt: "Summarize")
        XCTAssertTrue(draft.canSave)
        let body = try draft.body(requestID: "r")
        XCTAssertEqual(body["requestId"] as? String, "r")
        XCTAssertEqual(body["threadMode"] as? String, "new")
        XCTAssertEqual(body["enabled"] as? Bool, true)
        XCTAssertNil(body["threadId"])
        XCTAssertNil(body["id"])
        XCTAssertEqual(body["deviceId"] as? String, "cloud")
        draft.deviceId = "mac"
        draft.triggers = []
        XCTAssertFalse(draft.canSave)
        draft.triggers = [AutomationTrigger(type: .webhook), AutomationTrigger(type: .schedule)]
        XCTAssertFalse(draft.canSave)
        draft.triggers[1].cron = "0 9 * * 1-5"
        draft.triggers[1].timezone = "America/Boise"
        XCTAssertTrue(draft.canSave)
        let local = try draft.body(requestID: "r2")
        XCTAssertEqual(local["deviceId"] as? String, "mac")
        let triggers = try XCTUnwrap(local["triggers"] as? [[String: String]])
        XCTAssertEqual(triggers, [["type": "webhook"], ["type": "schedule", "cron": "0 9 * * 1-5", "timezone": "America/Boise"]])
    }

    func testUpdatePreservesStandingThreadAndClearsOldTargetOnNew() throws {
        let response = try decode(AutomationResult.self, #"{"automation":{"id":"daily","name":"QA","prompt":"Run","threadMode":"standing","threadId":"existing","enabled":false,"triggers":[{"type":"manual"}],"nextRunAt":1800000000000},"webhookUrl":"example"}"#)
        var draft = response.automation
        let update = try draft.body(requestID: "unused")
        XCTAssertEqual(update["threadId"] as? String, "existing")
        XCTAssertNil(update["requestId"])
        XCTAssertEqual(update["enabled"] as? Bool, false)
        XCTAssertNil(update["nextRunAt"])
        XCTAssertNil(update["webhookUrl"])
        draft.threadMode = .new
        XCTAssertTrue(try draft.body(requestID: "unused")["threadId"] is NSNull)
        draft.threadMode = .existing
        draft.threadId = nil
        XCTAssertFalse(draft.canSave)
    }

    func testHistoryAllowsCancellingOnlyActiveRuns() throws {
        for status in ["queued", "running", "completed", "failed", "cancelled"] {
            let run = try decode(RunResult.self, #"{"run":{"id":"r","automationId":"a","status":"\#(status)","trigger":"manual","createdAt":1800000000000,"threadId":"t"}}"#).run
            XCTAssertEqual(run.cancellable, ["queued", "running"].contains(status))
            XCTAssertEqual(run.threadId, "t")
        }
    }
}

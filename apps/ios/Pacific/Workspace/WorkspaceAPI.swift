import SwiftUI

// Keep JSON conversion and the async UniFFI calls outside the main actor.
struct WorkspaceAPI {
    let client: CoreClient

    func drive<T: Decodable>(_ action: String, _ body: [String: Any]) async throws -> T {
        try await call(action, body, drive: true)
    }

    func automations<T: Decodable>(_ action: String, _ body: [String: Any] = [:]) async throws -> T {
        try await call(action, body, drive: false)
    }

    private func call<T: Decodable>(_ action: String, _ body: [String: Any], drive: Bool) async throws -> T {
        try Task.checkCancellation()
        let data = try JSONSerialization.data(withJSONObject: body, options: [.withoutEscapingSlashes])
        if drive && data.count > DriveWrite.maxRequestBytes { throw DriveWrite.TooLarge() }
        let json = String(decoding: data, as: UTF8.self)
        let response: String
        if drive {
            response = try await client.driveCall(action: action, body: json)
        } else {
            response = try await client.automationCall(action: action, body: json)
        }
        return try JSONDecoder().decode(T.self, from: Data(response.utf8))
    }
}

extension View {
    func workspaceStyle() -> some View {
        scrollContentBackground(.hidden)
            .background(Color(uiColor: Palette.background))
            .font(Font(Fonts.ui(.sans, TypeScale.size(16))))
            .foregroundStyle(Color(uiColor: Palette.text))
            .tint(Color(uiColor: Palette.accent))
            .scrollDismissesKeyboard(.interactively)
    }
}

struct WorkspaceIssue: View {
    let message: String
    var retry: (() -> Void)?

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Label(message, systemImage: "exclamationmark.circle")
                .foregroundStyle(Color(uiColor: Palette.danger))
            if let retry { Button("Try Again", action: retry) }
        }.font(.callout)
    }
}

func workspaceDate(_ ms: Int64) -> String {
    Date(timeIntervalSince1970: Double(ms) / 1000).formatted(date: .abbreviated, time: .shortened)
}

extension UIViewController {
    func presentDrive(app: AppModel, folder: String = "", fileID: String? = nil, threadID: String? = nil, composer: ComposerBar? = nil) {
        guard let client = app.client else { return }
        view.endEditing(true)
        let attach: ((DriveEntry) -> Void)? = composer.map { bar in
            { [weak self, weak bar] entry in
                self?.dismiss(animated: true) {
                    guard let bar else { return }
                    if bar.images.count < 8, let data = entry.bytes, let image = UIImage(data: data),
                       let staged = AttachmentPicker.stage(image: image, name: (entry.name as NSString).deletingPathExtension) {
                        bar.addImages([staged])
                    } else {
                        // The session transport accepts images only. Other files travel as
                        // permanent Drive references that survive renames and moves.
                        bar.text += (bar.text.isEmpty || bar.text.hasSuffix("\n") ? "" : "\n") + entry.reference + "\n"
                    }
                    bar.becomeFirstResponder()
                }
            }
        }
        let drive = DriveBrowser(api: WorkspaceAPI(client: client), initial: folder, fileID: fileID, threadID: threadID, attach: attach)
        present(UIHostingController(rootView: drive), animated: true)
    }

    func presentAutomations(app: AppModel, threadID: String? = nil) {
        guard let client = app.client else { return }
        view.endEditing(true)
        let page = AutomationsView(app: app, api: WorkspaceAPI(client: client), threadID: threadID) { [weak self] id in
            self?.dismiss(animated: true) { self?.router?.openSession(id) }
        }
        present(UIHostingController(rootView: page), animated: true)
    }
}

extension AppModel {
    func driveFolder(for id: String) -> String {
        let thread = row(id)
        let owner = thread?.coordinatorId.flatMap { row($0) } ?? thread
        let label = owner?.isSpace == true ? (owner?.hasTitle == true ? owner?.title : owner?.id) : thread?.coordinatorId
        return DrivePath.folder(project: owner?.project?.name, space: label, delegated: thread?.coordinatorId != nil)
    }
}

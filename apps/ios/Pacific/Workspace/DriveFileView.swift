import QuickLook
import SwiftUI
import UniformTypeIdentifiers

struct DriveFileView: View {
    let api: WorkspaceAPI
    let document: DriveDocument
    let threadID: String?
    let attach: ((DriveEntry) -> Void)?
    @Environment(\.dismiss) private var dismiss
    @State private var entry: DriveEntry?
    @State private var text = ""
    @State private var originalText: String?
    @State private var preview: PreviewFile?
    @State private var issue: String?
    @State private var busy = false
    @State private var discard = false
    @State private var conflict = false
    @State private var copying = false
    @State private var copyPath = ""
    @State private var requestID = UUID()
    @FocusState private var focused: Bool

    private var editable: Bool { document.fileID == nil || originalText != nil }
    private var dirty: Bool { editable && text != (originalText ?? "") }
    private var path: String { entry?.path ?? document.path }

    var body: some View {
        NavigationStack {
            VStack(alignment: .leading, spacing: 12) {
                if let issue {
                    WorkspaceIssue(message: issue, retry: entry == nil && !editable ? { Task { await load() } } : nil)
                }
                if editable {
                    TextEditor(text: $text)
                        .font(Font(Fonts.ui(.mono, TypeScale.size(15)))).focused($focused)
                        .autocorrectionDisabled().textInputAutocapitalization(.never)
                        .scrollContentBackground(.hidden)
                        .accessibilityIdentifier("drive-editor")
                        .onChange(of: text) { requestID = UUID() }
                } else if let preview {
                    DriveQuickLook(file: preview)
                } else {
                    Spacer()
                }
                if let entry {
                    HStack {
                        Button("Copy Link", systemImage: "link") { UIPasteboard.general.string = entry.link }
                        Spacer()
                        if let preview { ShareLink(item: preview.url) }
                        if let attach {
                            Button("Attach", systemImage: "paperclip") { attach(entry) }.disabled(dirty)
                        }
                    }.buttonStyle(.bordered)
                }
            }
            .padding(.horizontal)
            .workspaceStyle()
            .navigationTitle((path as NSString).lastPathComponent)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close") { if dirty { discard = true } else { dismiss() } }
                }
                ToolbarItem(placement: .confirmationAction) {
                    if editable {
                        Button("Save") { save(path) }.disabled(entry != nil && !dirty)
                            .keyboardShortcut("s").accessibilityIdentifier("drive-save")
                    }
                }
                ToolbarItem(placement: .keyboard) {
                    Button("Done") { focused = false }
                }
            }
            .overlay { if busy { ProgressView() } }
            .disabled(busy)
            .task {
                if document.fileID == nil { focused = true } else { await load() }
            }
            .alert("Discard edits?", isPresented: $discard) {
                Button("Discard", role: .destructive) { dismiss() }
                Button("Keep Editing", role: .cancel) {}
            }
            .alert("Drive conflict", isPresented: $conflict) {
                Button("Save a Copy") { copyPath = path; copying = true }
                if entry != nil {
                    Button("Discard Edits and Reload", role: .destructive) { Task { await load() } }
                }
                Button("Keep Editing", role: .cancel) {}
            } message: {
                Text("The file changed or that name is taken. Your edits are still here.")
            }
            .alert("Save a Copy", isPresented: $copying) {
                TextField("New path", text: $copyPath).textInputAutocapitalization(.never).autocorrectionDisabled()
                Button("Save") { save(copyPath) }.disabled(copyPath == path || !DrivePath.valid(copyPath))
                Button("Cancel", role: .cancel) {}
            }
        }.interactiveDismissDisabled(dirty || busy)
    }

    private func load() async {
        guard let id = document.fileID else { return }
        busy = true
        defer { busy = false }
        do {
            let file: DriveEntry = try await api.drive("read", ["id": id])
            let content = try await Task.detached {
                guard let bytes = file.bytes else { throw CocoaError(.fileReadCorruptFile) }
                let type = UTType(filenameExtension: (file.name as NSString).pathExtension)
                let textual = file.mime?.hasPrefix("text/") == true || type?.conforms(to: .text) == true
                let decoded = file.text ?? (textual ? String(data: bytes, encoding: .utf8) : nil)
                return (decoded, decoded == nil ? try PreviewFile(name: file.name, data: bytes) : nil)
            }.value
            originalText = content.0
            text = content.0 ?? ""
            preview = content.1
            entry = file
            issue = nil
        } catch { issue = CloudStore.message(error) }
    }

    private func save(_ target: String) {
        busy = true
        let body = DriveWrite.text(text, path: target, original: entry, threadID: threadID,
                                   requestID: target == path ? requestID.uuidString : UUID().uuidString)
        Task {
            defer { busy = false }
            do {
                let _: DriveEntry = try await api.drive("write", body)
                dismiss()
            } catch {
                let message = CloudStore.message(error)
                if DriveWrite.isConflict(message) { conflict = true }
                else { issue = message }
            }
        }
    }
}

// Quick Look uses a file URL. Keep each preview isolated and delete it when closed.
private final class PreviewFile: Sendable {
    let url: URL
    private let directory: URL

    init(name: String, data: Data) throws {
        guard DrivePath.valid(name), !name.contains("/") else { throw CocoaError(.fileReadInvalidFileName) }
        directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        url = directory.appendingPathComponent(name)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        try data.write(to: url, options: [.atomic, .completeFileProtection])
    }

    deinit { try? FileManager.default.removeItem(at: directory) }
}

private struct DriveQuickLook: UIViewControllerRepresentable {
    let file: PreviewFile
    final class Source: NSObject, QLPreviewControllerDataSource {
        let file: PreviewFile
        init(_ file: PreviewFile) { self.file = file }
        func numberOfPreviewItems(in controller: QLPreviewController) -> Int { 1 }
        func previewController(_ controller: QLPreviewController, previewItemAt index: Int) -> QLPreviewItem { file.url as NSURL }
    }
    func makeCoordinator() -> Source { Source(file) }
    func makeUIViewController(context: Context) -> QLPreviewController {
        let controller = QLPreviewController()
        controller.dataSource = context.coordinator
        return controller
    }
    func updateUIViewController(_ controller: QLPreviewController, context: Context) {}
}

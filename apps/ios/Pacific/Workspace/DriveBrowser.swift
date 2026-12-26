import SwiftUI
import UniformTypeIdentifiers

struct DriveBrowser: View {
    let api: WorkspaceAPI
    let threadID: String?
    let attach: ((DriveEntry) -> Void)?
    @Environment(\.dismiss) private var dismiss
    @State private var folders: [String]
    @State private var document: DriveDocument?

    init(api: WorkspaceAPI, initial: String, fileID: String?, threadID: String?, attach: ((DriveEntry) -> Void)?) {
        self.api = api
        self.threadID = threadID
        self.attach = attach
        _folders = State(initialValue: DrivePath.ancestors(initial))
        _document = State(initialValue: fileID.map { DriveDocument(fileID: $0) })
    }

    var body: some View {
        NavigationStack(path: $folders) {
            directory("")
                .navigationDestination(for: String.self) { directory($0) }
        }
        .tint(Color(uiColor: Palette.accent))
        .sheet(item: $document) { doc in
            DriveFileView(api: api, document: doc, threadID: threadID, attach: attach)
        }
    }

    private func directory(_ path: String) -> some View {
        DriveFolderView(api: api, path: path, threadID: threadID, attach: attach, document: $document) { path in
            folders = DrivePath.ancestors(path)
        }
        .toolbar {
            ToolbarItem(placement: .confirmationAction) {
                Button("Done") { dismiss() }.accessibilityIdentifier("drive-close")
            }
        }
    }
}

struct DriveDocument: Identifiable {
    let id = UUID()
    var fileID: String?
    var path = ""
}

private struct DriveFolderView: View {
    let api: WorkspaceAPI
    let path: String
    let threadID: String?
    let attach: ((DriveEntry) -> Void)?
    @Binding var document: DriveDocument?
    let navigate: (String) -> Void
    @State private var entries: [DriveEntry] = []
    @State private var query = ""
    @State private var error: String?
    @State private var loading = true
    @State private var saving = false
    @State private var importing = false
    @State private var edit: Edit?
    @State private var name = ""
    @State private var deleting: DriveEntry?
    @State private var revision = UUID()

    private enum Edit {
        case folder, file, move(DriveEntry)
        var title: String {
            switch self {
            case .folder: "New Folder"
            case .file: "New Text File"
            case .move: "Move or Rename"
            }
        }
    }

    var body: some View {
        List {
            Section {
                if let error {
                    WorkspaceIssue(message: error) { revision = UUID() }
                } else if loading {
                    ProgressView()
                } else if entries.isEmpty {
                    Text(query.isEmpty ? "No files yet" : "No matches").foregroundStyle(.secondary)
                }
                ForEach(entries) { entry in row(entry) }
            } header: {
                Button { navigate("") } label: {
                    Label(path.isEmpty ? "Private Drive" : "Drive / \(path)", systemImage: "lock")
                        .textCase(nil).lineLimit(3)
                }.disabled(path.isEmpty)
            } footer: {
                Text("Private to your account in this workspace. Available on your signed-in devices.")
            }
            .listRowBackground(Color(uiColor: Palette.elevated))
        }
        .workspaceStyle()
        .navigationTitle(path.split(separator: "/").last.map(String.init) ?? "Drive")
        .navigationBarTitleDisplayMode(.inline)
        .searchable(text: $query, prompt: "Search this folder")
        .toolbar {
            ToolbarItem(placement: .primaryAction) {
                Menu {
                    Button("New Text File", systemImage: "doc.badge.plus") { name = ""; edit = .file }
                    Button("New Folder", systemImage: "folder.badge.plus") { name = ""; edit = .folder }
                    Button("Upload File", systemImage: "square.and.arrow.up") { importing = true }
                    if !path.isEmpty {
                        Button("Drive Root", systemImage: "externaldrive") { navigate("") }
                    }
                } label: { Label("Add to Drive", systemImage: "plus") }
                .accessibilityIdentifier("drive-add")
            }
        }
        .overlay { if saving { ProgressView().padding().background(.regularMaterial, in: Capsule()) } }
        .disabled(saving)
        .refreshable { await load() }
        .task(id: revision) { await load() }
        .onChange(of: query) { revision = UUID() }
        .onChange(of: document?.id) { if document == nil { revision = UUID() } }
        .alert(edit?.title ?? "", isPresented: Binding(get: { edit != nil }, set: { if !$0 { edit = nil } }), presenting: edit) { action in
            TextField("Path relative to Drive", text: $name).textInputAutocapitalization(.never).autocorrectionDisabled()
            Button("Cancel", role: .cancel) {}
            Button("Continue") { apply(action) }.disabled(!DrivePath.valid(name))
        } message: { action in
            if case .move = action { Text("Enter the full path from Drive, including the name.") }
            else { Text("Enter a name in this folder.") }
        }
        .alert("Delete from Drive?", isPresented: Binding(get: { deleting != nil }, set: { if !$0 { deleting = nil } }), presenting: deleting) { entry in
            Button("Delete", role: .destructive) {
                mutate { let _: WorkspaceAck = try await api.drive("delete", entry.guarded) }
            }
            Button("Cancel", role: .cancel) {}
        } message: { Text($0.path) }
        .fileImporter(isPresented: $importing, allowedContentTypes: [.data]) { result in
            mutate {
                let url = try result.get()
                let body = try await Task.detached {
                    let scoped = url.startAccessingSecurityScopedResource()
                    defer { if scoped { url.stopAccessingSecurityScopedResource() } }
                    let handle = try FileHandle(forReadingFrom: url)
                    defer { try? handle.close() }
                    let limit = DriveWrite.maxRequestBytes / 4 * 3
                    guard try handle.seekToEnd() <= UInt64(limit) else { throw DriveWrite.TooLarge() }
                    try handle.seek(toOffset: 0)
                    let bytes = try handle.readToEnd() ?? Data()
                    return bytes.base64EncodedString()
                }.value
                var request = ["path": DrivePath.child(url.lastPathComponent, in: path),
                               "base64": body, "requestId": UUID().uuidString]
                request["mime"] = UTType(filenameExtension: url.pathExtension)?.preferredMIMEType
                request["threadId"] = threadID
                let _: DriveEntry = try await api.drive("write", request)
            }
        }
    }

    private func row(_ entry: DriveEntry) -> some View {
        let folder = entry.dir == true
        return HStack {
            Button {
                if folder { navigate(entry.path) }
                else { document = DriveDocument(fileID: entry.id, path: entry.path) }
            } label: {
                HStack(spacing: 12) {
                    Image(systemName: folder ? "folder.fill" : "doc").foregroundStyle(Color(uiColor: Palette.accent))
                    VStack(alignment: .leading, spacing: 3) {
                        Text(query.isEmpty ? entry.name : entry.path).lineLimit(2)
                        let size = ByteCountFormatter.string(fromByteCount: entry.size ?? 0, countStyle: .file)
                        Text((folder ? "" : "\(size) · ") + workspaceDate(entry.updatedAt))
                            .font(.caption).foregroundStyle(.secondary)
                    }
                    Spacer()
                }.contentShape(Rectangle())
            }.buttonStyle(.plain).accessibilityIdentifier("drive-entry-\(entry.id)")
            Menu {
                if !folder {
                    if let attach { Button("Attach Link", systemImage: "paperclip") { attach(entry) } }
                    Button("Copy Link", systemImage: "link") { UIPasteboard.general.string = entry.link }
                }
                Button("Move or Rename", systemImage: "folder") { name = entry.path; edit = .move(entry) }
                Button("Delete", systemImage: "trash", role: .destructive) { deleting = entry }
            } label: { Label("File Actions", systemImage: "ellipsis").labelStyle(.iconOnly).frame(width: 36, height: 40) }
        }
    }

    private func apply(_ action: Edit) {
        let target = DrivePath.child(name, in: path)
        switch action {
        case .file: document = DriveDocument(path: target)
        case .folder:
            mutate { let _: DriveEntry = try await api.drive("mkdir", ["path": target]) }
        case .move(let entry):
            var request = entry.guarded
            request["to"] = name
            mutate { let _: DriveEntry = try await api.drive("move", request) }
        }
    }

    private func mutate(_ operation: @escaping () async throws -> Void) {
        saving = true
        Task {
            defer { saving = false }
            do {
                try await operation()
                revision = UUID()
            } catch {
                let message = CloudStore.message(error)
                self.error = DriveWrite.isConflict(message) ? "Drive conflict. Refresh to see the latest version or choose another name." : message
            }
        }
    }

    private func load() async {
        let key = revision
        loading = true
        error = nil
        let q = query.trimmingCharacters(in: .whitespacesAndNewlines)
        do {
            if !q.isEmpty { try await Task.sleep(for: .milliseconds(250)) }
            let list: DriveListing = try await api.drive(q.isEmpty ? "list" : "search", q.isEmpty ? ["path": path] : ["path": path, "query": q])
            guard key == revision, !Task.isCancelled else { return }
            entries = list.entries.sorted {
                if ($0.dir == true) != ($1.dir == true) { return $0.dir == true }
                return $0.name.localizedStandardCompare($1.name) == .orderedAscending
            }
        } catch {
            guard key == revision, !Task.isCancelled else { return }
            entries = []
            let message = CloudStore.message(error)
            // Context folders are virtual until their first write.
            if path.isEmpty || !(message.contains("404") || message.lowercased().contains("directory not found")) {
                self.error = message
            }
        }
        loading = false
    }
}

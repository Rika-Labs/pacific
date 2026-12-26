import SwiftUI

struct AutomationsView: View {
    let app: AppModel
    let api: WorkspaceAPI
    let threadID: String?
    let openThread: (String) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var items: [Automation] = []
    @State private var issue: String?
    @State private var busy = true
    @State private var creating = false
    @State private var webhook: String?
    @State private var createdWebhook: String?
    @State private var loadID = UUID()

    var body: some View {
        NavigationStack {
            List {
                if let issue {
                    WorkspaceIssue(message: issue) { Task { await load() } }
                } else if busy && items.isEmpty {
                    ProgressView()
                } else if items.isEmpty {
                    ContentUnavailableView("No automations", systemImage: "bolt",
                                           description: Text("Create a task to run manually, on a schedule, or from a webhook."))
                }
                ForEach(items) { item in
                    NavigationLink {
                        AutomationDetail(app: app, api: api, openThread: openThread, item: item)
                    } label: {
                        HStack(spacing: 12) {
                            Image(systemName: item.enabled ? "bolt.fill" : "pause.circle")
                                .foregroundStyle(Color(uiColor: item.enabled ? Palette.accent : Palette.secondary))
                            VStack(alignment: .leading, spacing: 4) {
                                Text(item.name).font(.headline)
                                Text(item.triggers.map { $0.type.rawValue.capitalized }.joined(separator: " · "))
                                if !item.enabled { Text("Paused") }
                                else if let next = item.nextRunAt { Text("Next \(workspaceDate(next))") }
                                else if let last = item.lastRunAt { Text("Last \(workspaceDate(last))") }
                            }.font(.subheadline)
                        }
                    }.accessibilityIdentifier("automation-\(item.id)")
                }.listRowBackground(Color(uiColor: Palette.elevated))
            }
            .workspaceStyle()
            .navigationTitle("Automations")
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Done") { dismiss() } }
                ToolbarItem(placement: .primaryAction) {
                    Button("New Automation", systemImage: "plus") { creating = true }
                        .accessibilityIdentifier("automation-add")
                }
            }
            .task { await load() }
            .refreshable { await load() }
            .sheet(isPresented: $creating, onDismiss: {
                webhook = createdWebhook
                createdWebhook = nil
            }) {
                AutomationEditor(app: app, api: api, draft: initial) { result in
                    loadID = UUID()
                    items.insert(result.automation, at: 0)
                    issue = nil
                    busy = false
                    createdWebhook = result.webhookUrl
                    creating = false
                }
            }
            .webhookNotice($webhook)
        }.tint(Color(uiColor: Palette.accent))
    }

    private var initial: Automation {
        var draft = Automation()
        if let threadID, let row = app.row(threadID) {
            draft.projectId = row.project?.id
            draft.spaceId = row.isSpace ? threadID : row.coordinatorId
            draft.deviceId = row.isCloud ? "cloud" : row.deviceId
            draft.harness = row.harness
            draft.model = row.model
        } else {
            draft.deviceId = "cloud"
        }
        return draft
    }

    private func load() async {
        let token = UUID()
        loadID = token
        busy = true
        do {
            let result: AutomationList = try await api.automations("list")
            guard token == loadID else { return }
            items = result.automations
            issue = nil
        } catch {
            guard token == loadID else { return }
            issue = CloudStore.message(error)
        }
        busy = false
    }
}

private struct AutomationDetail: View {
    let app: AppModel
    let api: WorkspaceAPI
    let openThread: (String) -> Void
    @State var item: Automation
    @Environment(\.dismiss) private var dismiss
    @State private var runs: [AutomationRun] = []
    @State private var issue: String?
    @State private var editing = false
    @State private var deleting = false
    @State private var rotating = false
    @State private var generateWebhook = false
    @State private var context = ""
    @State private var webhook: String?
    @State private var busy = false
    @State private var historyToken = UUID()
    @State private var runRequest = UUID()

    var body: some View {
        List {
            if let issue { WorkspaceIssue(message: issue) }
            Section {
                Text(item.prompt).textSelection(.enabled)
                LabeledContent("Run on", value: item.deviceId.map { $0 == "cloud" ? "Cloud" : app.deviceName($0) } ?? "Cloud")
                LabeledContent("Thread", value: item.threadMode.rawValue.capitalized)
                ForEach(item.triggers.indices, id: \.self) { i in
                    let trigger = item.triggers[i]
                    LabeledContent(trigger.type.rawValue.capitalized, value: [trigger.cron, trigger.timezone].compactMap { $0 }.joined(separator: " · "))
                }
                if let next = item.nextRunAt { LabeledContent("Next run", value: workspaceDate(next)) }
                Button(item.enabled ? "Pause" : "Resume", systemImage: item.enabled ? "pause" : "play") {
                    update(item.enabled ? "pause" : "resume")
                }
                if item.triggers.contains(where: { $0.type == .webhook }) {
                    Button("Rotate Webhook URL", systemImage: "arrow.triangle.2.circlepath") { rotating = true }
                }
            }.listRowBackground(Color(uiColor: Palette.elevated))

            Section {
                TextField("Optional run context", text: $context, axis: .vertical)
                    .onChange(of: context) { runRequest = UUID() }
                Button("Run Now", systemImage: "play.fill") {
                    perform {
                        var body = ["id": item.id, "requestId": runRequest.uuidString]
                        if !context.isEmpty { body["context"] = context }
                        let result: RunResult = try await api.automations("run", body)
                        runs.removeAll { $0.id == result.run.id }
                        runs.insert(result.run, at: 0)
                        context = ""
                        runRequest = UUID()
                    }
                }.disabled(!item.enabled).accessibilityIdentifier("automation-run")
            }
            Section("Run History") {
                if runs.isEmpty { Text("No runs yet").foregroundStyle(.secondary) }
                ForEach(runs) { run in
                    VStack(alignment: .leading, spacing: 8) {
                        Text([run.status.capitalized, run.trigger?.capitalized].compactMap { $0 }.joined(separator: " · ")).font(.headline)
                        Text(workspaceDate(run.createdAt)).font(.caption).foregroundStyle(.secondary)
                        if let error = run.error { Text(error).foregroundStyle(Color(uiColor: Palette.danger)) }
                        HStack {
                            if let id = run.threadId { Button("Open Thread") { openThread(id) } }
                            if run.cancellable {
                                Button("Cancel Run", role: .destructive) {
                                    perform {
                                        let _: WorkspaceAck = try await api.automations("cancel", ["id": run.id])
                                        await refresh()
                                    }
                                }
                            }
                        }.buttonStyle(.borderless)
                    }
                }
            }.listRowBackground(Color(uiColor: Palette.elevated))
            Button("Delete Automation", role: .destructive) { deleting = true }
        }
        .workspaceStyle()
        .navigationTitle(item.name)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar { Button("Edit") { editing = true }.disabled(busy) }
        .sheet(isPresented: $editing, onDismiss: {
            if generateWebhook {
                generateWebhook = false
                update("rotate_webhook")
            }
        }) {
            AutomationEditor(app: app, api: api, draft: item) { result in
                historyToken = UUID()
                // Adding a webhook in an update needs an initial URL from rotation.
                generateWebhook = !item.triggers.contains { $0.type == .webhook }
                    && result.automation.triggers.contains { $0.type == .webhook }
                item = result.automation
                editing = false
            }
        }
        .alert("Delete this automation?", isPresented: $deleting) {
            Button("Delete", role: .destructive) {
                perform {
                    let _: WorkspaceAck = try await api.automations("delete", ["id": item.id])
                    dismiss()
                }
            }
            Button("Cancel", role: .cancel) {}
        }
        .alert("Replace the current webhook URL?", isPresented: $rotating) {
            Button("Rotate", role: .destructive) { update("rotate_webhook") }
            Button("Cancel", role: .cancel) {}
        } message: { Text("The previous URL will stop working.") }
        .webhookNotice($webhook)
        .disabled(busy)
        .overlay { if busy { ProgressView() } }
        .refreshable { await refresh() }
        .task {
            await refresh()
            while !Task.isCancelled {
                do { try await Task.sleep(for: .seconds(6)) } catch { return }
                if !editing && !busy && runs.contains(where: \.cancellable) { await refresh() }
            }
        }
    }

    private func refresh() async {
        let token = UUID()
        historyToken = token
        do {
            let history: RunHistory = try await api.automations("runs", ["id": item.id])
            guard token == historyToken, !Task.isCancelled else { return }
            runs = history.runs.sorted { $0.createdAt > $1.createdAt }
            let result: AutomationResult = try await api.automations("get", ["id": item.id])
            guard token == historyToken, !Task.isCancelled else { return }
            item = result.automation
            issue = nil
        } catch {
            if token == historyToken { issue = CloudStore.message(error) }
        }
    }

    private func update(_ action: String) {
        perform {
            let result: AutomationResult = try await api.automations(action, ["id": item.id])
            item = result.automation
            webhook = result.webhookUrl
        }
    }

    private func perform(_ action: @escaping () async throws -> Void) {
        busy = true
        historyToken = UUID()
        issue = nil
        Task {
            defer { busy = false }
            do { try await action() } catch { issue = CloudStore.message(error) }
        }
    }
}

private extension View {
    func webhookNotice(_ url: Binding<String?>) -> some View {
        alert("Save your webhook URL", isPresented: Binding(get: { url.wrappedValue != nil }, set: { if !$0 { url.wrappedValue = nil } }), presenting: url.wrappedValue) { secret in
            Button("Copy URL") {
                UIPasteboard.general.setItems([["public.utf8-plain-text": secret]], options: [.localOnly: true])
            }
            Button("Close", role: .cancel) {}
        } message: { _ in Text("You can copy this URL only once. Keep it private.") }
    }
}

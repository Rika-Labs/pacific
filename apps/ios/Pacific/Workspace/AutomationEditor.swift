import SwiftUI

struct AutomationEditor: View {
    let app: AppModel
    let api: WorkspaceAPI
    @State var draft: Automation
    let saved: (AutomationResult) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var saving = false
    @State private var issue: String?
    @State private var requestID = UUID()
    @State private var query = ""
    @State private var selectingThread = false
    @FocusState private var focusName: Bool

    private var cloud: Bool { draft.deviceId == nil || draft.deviceId == "cloud" }
    private var projects: [ProjectOption] { app.projectOptions.filter { cloud || $0.device == draft.deviceId } }
    private var spaces: [SessionRowVM] {
        app.frontPage.spaces.filter {
            guard let row = app.row($0.id) else { return false }
            return row.project?.id == draft.projectId && (cloud || row.deviceId == draft.deviceId)
        }
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("Name", text: $draft.name).focused($focusName).accessibilityIdentifier("automation-name")
                    TextField("What should the agent do?", text: $draft.prompt, axis: .vertical)
                        .lineLimit(3...10).accessibilityIdentifier("automation-prompt")
                    Toggle("Enabled", isOn: $draft.enabled)
                }.listRowBackground(Color(uiColor: Palette.elevated))
                destination
                triggers
                agent
            }
            .navigationDestination(isPresented: $selectingThread) {
                List(app.search(query).filter { !$0.isSpace }, id: \.id) { row in
                    Button {
                        selectingThread = false
                        draft.threadId = row.id
                        if let thread = app.row(row.id) {
                            draft.deviceId = thread.isCloud ? "cloud" : thread.deviceId
                            draft.projectId = thread.project?.id
                            draft.spaceId = thread.coordinatorId
                        }
                    } label: {
                        HStack {
                            Text(row.title)
                            if draft.threadId == row.id { Image(systemName: "checkmark") }
                        }
                    }
                }.searchable(text: $query).navigationTitle("Choose Thread")
            }
            .workspaceStyle()
            .navigationTitle(draft.id.isEmpty ? "New Automation" : "Edit Automation")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Save") { save() }.disabled(!draft.canSave).accessibilityIdentifier("automation-save")
                }
                ToolbarItem(placement: .keyboard) {
                    Button("Done") { UIApplication.shared.sendAction(#selector(UIResponder.resignFirstResponder), to: nil, from: nil, for: nil) }
                }
            }
            .alert("Couldn't save automation", isPresented: Binding(get: { issue != nil }, set: { if !$0 { issue = nil } })) {
                Button("OK", role: .cancel) {}
            } message: { Text(issue ?? "") }
            .disabled(saving)
            .overlay { if saving { ProgressView() } }
            .onAppear { focusName = draft.id.isEmpty && draft.name.isEmpty }
        }.interactiveDismissDisabled()
    }

    private var agent: some View {
        let harnesses = fallbackHarnesses().filter { $0.offered && (!cloud || AppModel.cloudHarnesses.contains($0.id)) }
        return Section("Agent") {
            Picker("Harness", selection: Binding(get: { draft.harness }, set: { value in
                if value != draft.harness { draft.model = nil }
                draft.harness = value
            })) {
                Text("Default").tag(nil as String?)
                ForEach(harnesses, id: \.id) { harness in Text(harness.label).tag(Optional(harness.id)) }
                if let id = draft.harness, !harnesses.contains(where: { $0.id == id }) { Text(id).tag(Optional(id)) }
            }
            if let harness = draft.harness {
                let models = fallbackModels(harness: harness)
                Picker("Model", selection: $draft.model) {
                    Text("Default").tag(nil as String?)
                    ForEach(models, id: \.id) { model in Text(model.label).tag(Optional(model.id)) }
                    if let id = draft.model, !models.contains(where: { $0.id == id }) { Text(id).tag(Optional(id)) }
                }
            }
            DisclosureGroup("Custom IDs") {
                TextField("Harness ID", text: optional($draft.harness))
                TextField("Model ID", text: optional($draft.model))
            }.textInputAutocapitalization(.never).autocorrectionDisabled()
        }
    }

    private func optional(_ field: Binding<String?>) -> Binding<String> {
        Binding(get: { field.wrappedValue ?? "" }, set: { field.wrappedValue = $0.isEmpty ? nil : $0 })
    }

    @ViewBuilder private var destination: some View {
        Section("Thread") {
            Picker("Each run", selection: $draft.threadMode) {
                Text("New thread").tag(Automation.Mode.new)
                Text("Standing thread").tag(Automation.Mode.standing)
                Text("Existing thread").tag(Automation.Mode.existing)
            }.accessibilityIdentifier("automation-mode").onChange(of: draft.threadMode) { draft.threadId = nil }
            if draft.threadMode == .existing {
                Button(draft.threadId.flatMap { app.row($0)?.title } ?? "Choose Thread") { selectingThread = true }
                TextField("Thread ID", text: optional($draft.threadId))
                    .textInputAutocapitalization(.never).autocorrectionDisabled()
            }
        }
        Section {
            Picker("Run on", selection: Binding(get: { draft.deviceId ?? "cloud" }, set: { id in
                guard id != draft.deviceId else { return }
                draft.deviceId = id
                if cloud, let harness = draft.harness, !AppModel.cloudHarnesses.contains(harness) {
                    draft.harness = nil
                    draft.model = nil
                }
                if !cloud && !projects.contains(where: { $0.id == draft.projectId }) {
                    draft.projectId = nil
                    draft.spaceId = nil
                }
            })) {
                Text("Cloud").tag("cloud")
                ForEach(app.hostOptions, id: \.id) { host in
                    Text(host.name + (host.online ? "" : " · Offline")).tag(host.id)
                }
                if let id = draft.deviceId, !cloud && !app.hostOptions.contains(where: { $0.id == id }) {
                    Text(app.deviceName(id)).tag(id)
                }
            }.accessibilityIdentifier("automation-host")
            Picker("Project", selection: Binding(get: { draft.projectId }, set: { id in
                if draft.projectId != id { draft.spaceId = nil }
                draft.projectId = id
            })) {
                Text("No project").tag(nil as String?)
                ForEach(projects, id: \.id) { p in
                    Text("\(p.groupName) · \(p.isCloud ? "Cloud" : p.deviceName)").tag(Optional(p.id))
                }
                if let id = draft.projectId, !projects.contains(where: { $0.id == id }) {
                    Text(id).tag(Optional(id))
                }
            }
            Picker("Space", selection: $draft.spaceId) {
                Text("None").tag(nil as String?)
                ForEach(spaces, id: \.id) { row in Text(row.title).tag(Optional(row.id)) }
                if let id = draft.spaceId, !spaces.contains(where: { $0.id == id }) {
                    Text(app.row(id)?.title ?? id).tag(Optional(id))
                }
            }
        } footer: {
            Text(cloud ? "Cloud runs independently of your computers." : "If this computer is offline, runs queue until it reconnects.")
        }
    }

    private func trigger(_ type: AutomationTrigger.Kind) -> Binding<Bool> {
        Binding(get: { draft.triggers.contains { $0.type == type } }, set: { enabled in
            draft.triggers.removeAll { $0.type == type }
            if enabled { draft.triggers.append(AutomationTrigger(type: type)) }
        })
    }

    private var triggers: some View {
        Section {
            Toggle("Manual", isOn: trigger(.manual)).accessibilityIdentifier("automation-manual")
            Toggle("Webhook", isOn: trigger(.webhook))
            ForEach(draft.triggers.indices, id: \.self) { i in
                if draft.triggers[i].type == .schedule {
                    VStack(alignment: .leading) {
                        TextField("Cron expression", text: optional($draft.triggers[i].cron))
                            .accessibilityIdentifier("automation-cron")
                        TextField("Time zone", text: optional($draft.triggers[i].timezone))
                        Button("Remove Schedule", role: .destructive) { draft.triggers.remove(at: i) }
                    }.autocorrectionDisabled().textInputAutocapitalization(.never)
                }
            }
            Button("Add Schedule", systemImage: "calendar.badge.plus") {
                draft.triggers.append(AutomationTrigger(type: .schedule, cron: "0 9 * * 1-5", timezone: TimeZone.current.identifier))
            }
        } header: { Text("Triggers") } footer: {
            if draft.triggers.isEmpty { Text("Choose at least one trigger.") }
            else if draft.triggers.contains(where: { $0.type == .schedule }) {
                Text("Use five cron fields and a time zone such as America/Boise. 0 9 * * 1-5 runs at 9 AM on weekdays.")
            }
        }
    }

    private func save() {
        saving = true
        Task {
            defer { saving = false }
            do {
                let result: AutomationResult = try await api.automations(draft.id.isEmpty ? "create" : "update", draft.body(requestID: requestID.uuidString))
                saved(result)
            } catch { issue = CloudStore.message(error) }
        }
    }
}

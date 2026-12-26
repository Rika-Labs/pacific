import UIKit

final class NewSpaceViewController: UIViewController, UITextFieldDelegate, UITextViewDelegate {
    private let app: AppModel
    private let onCreated: (String) -> Void

    private let scroll = UIScrollView()
    private let stack = UIStackView()
    private let nameField = UITextField()
    private let goalView = UITextView()
    private let goalPlaceholder = UILabel()
    private let projectButton = UIButton(type: .system)
    private let modelButton = UIButton(type: .system)
    private let effortButton = UIButton(type: .system)
    private let hintLabel = UILabel()
    private var createItem: UIBarButtonItem!

    private var cloudToken: AnyObject?
    private var creating = false
    private var projectId: String?
    private var hostId: String?
    private var harness: String
    private var modelId: String?
    private var effort: String?
    private var models: [ModelChoice] = []

    init(app: AppModel, onCreated: @escaping (String) -> Void) {
        self.app = app
        self.onCreated = onCreated
        let draft = app.lastDraft
        self.harness = draft.harness
        self.modelId = draft.model
        self.effort = draft.effort
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) { fatalError() }

    private var projects: [ProjectOption] {
        app.projectOptions
    }

    private var selectedProject: ProjectOption? {
        projects.first { $0.id == projectId }
    }

    private var deviceId: String {
        selectedProject?.device ?? hostId ?? ""
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.background
        title = "New Space"

        navigationItem.leftBarButtonItem = UIBarButtonItem(systemItem: .cancel, primaryAction: UIAction { [weak self] _ in
            self?.dismiss(animated: true)
        })
        createItem = UIBarButtonItem(title: "Create", primaryAction: UIAction { [weak self] _ in
            self?.createSpace()
        })
        createItem.style = .done
        createItem.isEnabled = false
        createItem.accessibilityIdentifier = "space-create-confirm"
        navigationItem.rightBarButtonItem = createItem

        let last = app.lastDraft
        if let pid = last.projectId, projects.contains(where: { $0.id == pid }) {
            projectId = pid
        } else if let first = projects.first(where: \.online) ?? projects.first {
            projectId = first.id
        } else {
            hostId = app.hostOptions.first(where: \.online)?.id ?? app.hostOptions.first?.id
        }

        buildUI()
        cloudToken = app.cloud.observe { [weak self] in self?.refreshPickers() }
        if app.cloud.info == nil { app.cloud.refresh() }
        loadModels()
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        nameField.becomeFirstResponder()
    }

    private func buildUI() {
        scroll.alwaysBounceVertical = true
        scroll.keyboardDismissMode = .interactive
        scroll.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(scroll)

        stack.axis = .vertical
        stack.spacing = 18
        stack.translatesAutoresizingMaskIntoConstraints = false
        scroll.addSubview(stack)

        // Name card
        nameField.font = Fonts.ui(.sansMedium, 16)
        nameField.textColor = Palette.text
        nameField.tintColor = Palette.accent
        nameField.attributedPlaceholder = NSAttributedString(
            string: "e.g. Mobile Polish",
            attributes: [.foregroundColor: Palette.tertiary, .font: Fonts.ui(.sans, 16)]
        )
        nameField.returnKeyType = .next
        nameField.delegate = self
        nameField.accessibilityIdentifier = "space-name-field"
        nameField.addTarget(self, action: #selector(nameChanged), for: .editingChanged)
        stack.addArrangedSubview(fieldSection("Name", content: cardWrap(nameField, minHeight: 48)))

        // Goal card
        goalView.font = Fonts.ui(.sans, 15)
        goalView.textColor = Palette.text
        goalView.tintColor = Palette.accent
        goalView.backgroundColor = .clear
        goalView.isScrollEnabled = false
        goalView.textContainerInset = UIEdgeInsets(top: 12, left: 10, bottom: 12, right: 10)
        goalView.delegate = self
        goalView.accessibilityIdentifier = "space-goal-field"
        goalPlaceholder.text = "What should this space coordinate? (optional)"
        goalPlaceholder.font = Fonts.ui(.sans, 15)
        goalPlaceholder.textColor = Palette.tertiary
        goalPlaceholder.numberOfLines = 0
        goalPlaceholder.translatesAutoresizingMaskIntoConstraints = false
        goalView.addSubview(goalPlaceholder)
        NSLayoutConstraint.activate([
            goalPlaceholder.topAnchor.constraint(equalTo: goalView.topAnchor, constant: 12),
            goalPlaceholder.leadingAnchor.constraint(equalTo: goalView.leadingAnchor, constant: 15),
            goalPlaceholder.trailingAnchor.constraint(equalTo: goalView.trailingAnchor, constant: -15),
        ])
        stack.addArrangedSubview(fieldSection("Goal", content: cardWrap(goalView, minHeight: 88, inset: false)))

        // Project & Model pickers
        configurePickerButton(projectButton, id: "space-project-picker")
        projectButton.showsMenuAsPrimaryAction = true

        configurePickerButton(modelButton, id: "space-model-picker")
        modelButton.addAction(UIAction { [weak self] _ in self?.presentModelPicker() }, for: .touchUpInside)

        configurePickerButton(effortButton, id: "space-effort-picker")
        effortButton.showsMenuAsPrimaryAction = true

        stack.addArrangedSubview(fieldSection("Project", content: projectButton))
        stack.addArrangedSubview(fieldSection("Model", content: modelButton))
        stack.addArrangedSubview(fieldSection("Reasoning effort", content: effortButton))

        hintLabel.text = "A space speaks first when created, then stays quiet unless it chooses to reply."
        hintLabel.font = Fonts.ui(.sans, 13)
        hintLabel.textColor = Palette.tertiary
        hintLabel.numberOfLines = 0
        stack.addArrangedSubview(hintLabel)

        NSLayoutConstraint.activate([
            scroll.topAnchor.constraint(equalTo: view.safeAreaLayoutGuide.topAnchor),
            scroll.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            scroll.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            scroll.bottomAnchor.constraint(equalTo: view.keyboardLayoutGuide.topAnchor),

            stack.topAnchor.constraint(equalTo: scroll.contentLayoutGuide.topAnchor, constant: 16),
            stack.bottomAnchor.constraint(equalTo: scroll.contentLayoutGuide.bottomAnchor, constant: -28),
            stack.leadingAnchor.constraint(equalTo: scroll.frameLayoutGuide.leadingAnchor, constant: 20),
            stack.trailingAnchor.constraint(equalTo: scroll.frameLayoutGuide.trailingAnchor, constant: -20),
        ])

        refreshPickers()
    }

    private func fieldSection(_ label: String, content: UIView) -> UIView {
        let title = UILabel()
        title.text = label
        title.font = Fonts.ui(.sansMedium, 13)
        title.textColor = Palette.secondary
        let col = UIStackView(arrangedSubviews: [title, content])
        col.axis = .vertical
        col.spacing = 6
        return col
    }

    private func cardWrap(_ inner: UIView, minHeight: CGFloat, inset: Bool = true) -> UIView {
        let card = UIView()
        card.backgroundColor = Palette.elevated
        card.layer.cornerRadius = 14
        card.layer.cornerCurve = .continuous
        card.layer.borderWidth = 1 / max(1, traitCollection.displayScale)
        card.layer.borderColor = Palette.hairline.cgColor
        inner.translatesAutoresizingMaskIntoConstraints = false
        card.addSubview(inner)
        let hPad: CGFloat = inset ? 14 : 0
        let vPad: CGFloat = inset ? 10 : 0
        NSLayoutConstraint.activate([
            card.heightAnchor.constraint(greaterThanOrEqualToConstant: minHeight),
            inner.topAnchor.constraint(equalTo: card.topAnchor, constant: vPad),
            inner.bottomAnchor.constraint(equalTo: card.bottomAnchor, constant: -vPad),
            inner.leadingAnchor.constraint(equalTo: card.leadingAnchor, constant: hPad),
            inner.trailingAnchor.constraint(equalTo: card.trailingAnchor, constant: -hPad),
        ])
        return card
    }

    private func configurePickerButton(_ button: UIButton, id: String) {
        var cfg = UIButton.Configuration.filled()
        cfg.baseBackgroundColor = Palette.elevated
        cfg.baseForegroundColor = Palette.text
        cfg.cornerStyle = .medium
        cfg.contentInsets = NSDirectionalEdgeInsets(top: 13, leading: 14, bottom: 13, trailing: 14)
        cfg.imagePadding = 10
        button.configuration = cfg
        button.contentHorizontalAlignment = .leading
        button.accessibilityIdentifier = id
        button.layer.cornerRadius = 14
        button.layer.cornerCurve = .continuous
        button.clipsToBounds = true
    }

    @objc private func nameChanged() {
        let ok = !(nameField.text?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true)
        createItem.isEnabled = !creating && ok && (!deviceId.isEmpty)
    }

    func textFieldShouldReturn(_ textField: UITextField) -> Bool {
        goalView.becomeFirstResponder()
        return false
    }

    func textViewDidChange(_ textView: UITextView) {
        goalPlaceholder.isHidden = !textView.text.isEmpty
    }

    private var activeModel: ModelChoice? {
        modelId == nil
            ? models.first { $0.harness == harness }
            : models.first { $0.harness == harness && $0.id == modelId }
    }

    private func loadModels() {
        let dev = deviceId
        let cloud = dev.hasPrefix("cloud-")
        if cloud && !AppModel.cloudHarnesses.contains(harness) {
            harness = "claude-code"
            modelId = nil
            effort = nil
        }
        models = fallbackHarnesses().filter { $0.offered && (!cloud || AppModel.cloudHarnesses.contains($0.id)) }.flatMap { h in
            fallbackModels(harness: h.id).map {
                ModelChoice(harness: h.id, harnessLabel: h.label, id: $0.id, label: $0.label, efforts: $0.reasoningLevels, detail: $0.description)
            }
        }
        refreshPickers()
        guard !dev.isEmpty else { return }
        Task { @MainActor [weak self] in
            guard let self else { return }
            let fresh = cloud ? await self.app.cloudModels() : await self.app.models(for: dev)
            guard !fresh.isEmpty, self.deviceId == dev else { return }
            self.models = fresh
            self.refreshPickers()
        }
    }

    private func refreshPickers() {
        var pCfg = projectButton.configuration
        if let p = selectedProject {
            pCfg?.title = p.groupName
            pCfg?.subtitle = p.deviceName
            pCfg?.image = ProjectTile.image(name: p.groupName, colorIndex: p.colorIndex, side: 18)
        } else if deviceId.hasPrefix("cloud-") {
            pCfg?.title = "No project"
            pCfg?.subtitle = "Cloud"
            pCfg?.image = UIImage(systemName: "cloud")
        } else if let host = app.hostOptions.first(where: { $0.id == hostId }) {
            pCfg?.title = "No project"
            pCfg?.subtitle = host.name
            pCfg?.image = UIImage(systemName: "desktopcomputer")
        } else {
            pCfg?.title = "No computer available"
            pCfg?.subtitle = "Connect a computer to create a space"
            pCfg?.image = UIImage(systemName: "desktopcomputer")
        }
        projectButton.configuration = pCfg
        projectButton.menu = buildProjectMenu()

        let chosen = activeModel
        let modelLabelText = chosen?.label ?? modelId.map { modelLabel(harness: harness, model: $0) } ?? HarnessNames.label(harness)
        var mCfg = modelButton.configuration
        mCfg?.title = modelLabelText
        mCfg?.subtitle = chosen?.harnessLabel ?? HarnessNames.label(harness)
        mCfg?.image = BrandMarks.image(for: harness, side: 16)
        modelButton.configuration = mCfg

        let efforts = chosen?.efforts ?? []
        effortButton.superview?.isHidden = efforts.isEmpty
        if !efforts.isEmpty {
            let current = effort ?? efforts[efforts.count / 2]
            var eCfg = effortButton.configuration
            eCfg?.title = reasoningLabel(level: current)
            eCfg?.image = UIImage(systemName: "gauge.with.dots.needle.67percent")
            effortButton.configuration = eCfg
            effortButton.menu = UIMenu(title: "Reasoning effort", children: efforts.map { level in
                UIAction(title: reasoningLabel(level: level), state: level == current ? .on : .off) { [weak self] _ in
                    self?.effort = level
                    self?.refreshPickers()
                }
            })
        }
        nameChanged()
    }

    private func buildProjectMenu() -> UIMenu {
        var groups: [[ProjectOption]] = []
        for p in projects {
            if let i = groups.firstIndex(where: { $0[0].groupKey == p.groupKey && $0[0].device == p.device }) {
                groups[i].append(p)
            } else {
                groups.append([p])
            }
        }
        groups.sort { $0[0].groupName.localizedCaseInsensitiveCompare($1[0].groupName) == .orderedAscending }
        var sections: [UIMenuElement] = [
            UIMenu(options: .displayInline, children: groups.map { members in
                let pick = members.first { $0.id == projectId } ?? members.first(where: \.online) ?? members[0]
                return UIAction(
                    title: pick.groupName,
                    subtitle: pick.deviceName,
                    image: ProjectTile.image(name: pick.groupName, colorIndex: pick.colorIndex, side: 18),
                    state: pick.id == projectId ? .on : .off
                ) { [weak self] _ in
                    self?.projectId = pick.id
                    self?.hostId = nil
                    self?.loadModels()
                }
            })
        ]
        if let device = app.cloud.info?.deviceId, app.cloud.available {
            sections.append(UIMenu(title: "Cloud", options: .displayInline, children: [
                UIAction(title: "Cloud · No project", image: UIImage(systemName: "cloud"),
                         state: projectId == nil && hostId == device ? .on : .off) { [weak self] _ in
                    self?.projectId = nil
                    self?.hostId = device
                    self?.loadModels()
                }
            ]))
        }
        if !app.hostOptions.isEmpty {
            sections.append(UIMenu(title: "No project", options: .displayInline, children: app.hostOptions.map { h in
                UIAction(
                    title: h.name,
                    subtitle: h.online ? "Online" : "Offline",
                    image: UIImage(systemName: "desktopcomputer"),
                    state: projectId == nil && hostId == h.id ? .on : .off
                ) { [weak self] _ in
                    self?.projectId = nil
                    self?.hostId = h.id
                    self?.loadModels()
                }
            }))
        }
        return UIMenu(title: "Project", children: sections)
    }

    private func presentModelPicker() {
        var order: [String] = [harness]
        for m in models where !order.contains(m.harness) { order.append(m.harness) }
        let tabs = order.compactMap { h -> ModelPickerTab? in
            let choices = models.filter { $0.harness == h }
            guard let first = choices.first else { return nil }
            let rows = choices.map { ModelPickerRow(id: $0.id, label: $0.label, detail: $0.detail) }
            return ModelPickerTab(harness: h, label: first.harnessLabel) { rows }
        }
        let cloud = deviceId.hasPrefix("cloud-")
        let host = (name: cloud ? "Cloud" : app.deviceName(deviceId), symbol: cloud ? "cloud" : "desktopcomputer")
        let sheet = ModelPickerViewController.sheet(tabs: tabs, harness: harness, model: modelId, host: host) { [weak self] h, model in
            guard let self else { return }
            if h != self.harness { self.effort = nil }
            self.harness = h
            self.modelId = model.id
            self.refreshPickers()
        }
        present(sheet, animated: true)
    }

    private func createSpace() {
        let name = nameField.text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        guard !name.isEmpty else { return }
        let goal = goalView.text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !creating else { return }
        creating = true
        createItem.isEnabled = false
        Task { @MainActor in
            do {
                guard let spaceId = try await app.createSpace(
                    name: name,
                    goal: goal.isEmpty ? nil : goal,
                    projectId: projectId,
                    hostId: hostId,
                    harness: harness,
                    model: modelId ?? activeModel?.id,
                    effort: effort
                ) else { throw CoreError.Closed }
                dismiss(animated: true) { [onCreated] in onCreated(spaceId) }
            } catch {
                creating = false
                createItem.isEnabled = true
                let alert = UIAlertController(
                    title: "Couldn't create the space",
                    message: CloudStore.message(error),
                    preferredStyle: .alert
                )
                alert.addAction(UIAlertAction(title: "OK", style: .default))
                present(alert, animated: true)
            }
        }
    }
}

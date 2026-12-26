import UIKit

final class MainTabController: UIViewController, AppRouter, UINavigationControllerDelegate, UIGestureRecognizerDelegate {
    private let app: AppModel

    private lazy var sessionsList: SessionsViewController = {
        let list = SessionsViewController(app: app)
        list.inDrawer = true
        list.onOpenSettings = { [weak self] in self?.showSettings() }
        list.onNewThread = { [weak self] in self?.presentNewSession(prompt: nil) }
        list.onNewSpace = { [weak self] in self?.presentNewSpace() }
        return list
    }()

    private lazy var drawerNav: UINavigationController = {
        let nav = UINavigationController(rootViewController: sessionsList)
        nav.navigationBar.prefersLargeTitles = false
        nav.navigationBar.titleTextAttributes = [.font: Fonts.ui(.sansSemibold, 17), .foregroundColor: Palette.text]
        nav.navigationBar.tintColor = Palette.text
        nav.isToolbarHidden = true
        return nav
    }()

    private lazy var canvasNav: UINavigationController = {
        let nav = UINavigationController()
        nav.navigationBar.prefersLargeTitles = false
        nav.navigationBar.titleTextAttributes = [.font: Fonts.ui(.sansSemibold, 17), .foregroundColor: Palette.text]
        nav.navigationBar.tintColor = Palette.text
        nav.delegate = self
        return nav
    }()

    private let scrim = UIView()
    private let drawerContainer = UIView()
    private let drawerEdge = UIView()
    private var voiceToken: AnyObject?
    private var appToken: AnyObject?
    private var drawerOpen = false
    private var drawerProgress: CGFloat = 0
    private var edgePan: UIScreenEdgePanGestureRecognizer!
    private var closePan: UIPanGestureRecognizer!
    private var lastWidth: CGFloat = 0

    init(app: AppModel) {
        self.app = app
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) { fatalError() }

    private var drawerWidth: CGFloat {
        let w = view.bounds.width
        guard w > 0 else { return 320 }
        return min(max((w * 0.85).rounded(), 296), 360)
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.background

        addChild(canvasNav)
        canvasNav.view.frame = view.bounds
        canvasNav.view.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        view.addSubview(canvasNav.view)
        canvasNav.didMove(toParent: self)

        scrim.backgroundColor = Palette.dual(UIColor.black.withAlphaComponent(0.24), UIColor.black.withAlphaComponent(0.5))
        scrim.alpha = 0
        scrim.isUserInteractionEnabled = false
        let tapScrim = UITapGestureRecognizer(target: self, action: #selector(handleScrimTap))
        scrim.addGestureRecognizer(tapScrim)
        view.addSubview(scrim)

        drawerContainer.backgroundColor = Palette.drawer
        drawerContainer.clipsToBounds = false
        drawerContainer.layer.shadowColor = UIColor.black.cgColor
        drawerContainer.layer.shadowOpacity = 0
        drawerContainer.layer.shadowRadius = 24
        drawerContainer.layer.shadowOffset = CGSize(width: 6, height: 0)
        view.addSubview(drawerContainer)

        addChild(drawerNav)
        drawerNav.view.frame = drawerContainer.bounds
        drawerNav.view.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        drawerNav.view.backgroundColor = Palette.drawer
        drawerContainer.addSubview(drawerNav.view)
        drawerNav.didMove(toParent: self)

        drawerEdge.backgroundColor = Palette.hairline
        drawerContainer.addSubview(drawerEdge)

        edgePan = UIScreenEdgePanGestureRecognizer(target: self, action: #selector(handleEdgePan(_:)))
        edgePan.edges = .left
        edgePan.delegate = self
        view.addGestureRecognizer(edgePan)

        closePan = UIPanGestureRecognizer(target: self, action: #selector(handleClosePan(_:)))
        closePan.delegate = self
        view.addGestureRecognizer(closePan)

        showDraft(prompt: nil, focus: false)

        voiceToken = app.voice.observe { [weak self] in self?.syncCanvasChrome() }
        appToken = app.observe { [weak self] in self?.syncCanvasChrome() }
        applyDrawerProgress(0)
        syncAccessibility()
    }

    override var childForStatusBarStyle: UIViewController? {
        drawerOpen ? drawerNav : canvasNav
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        scrim.frame = view.bounds
        let dw = drawerWidth
        if lastWidth != view.bounds.width || drawerContainer.bounds.size != CGSize(width: dw, height: view.bounds.height) {
            lastWidth = view.bounds.width
            drawerContainer.bounds = CGRect(x: 0, y: 0, width: dw, height: view.bounds.height)
            drawerContainer.center = CGPoint(x: dw / 2, y: view.bounds.height / 2)
            let px = 1 / max(1, traitCollection.displayScale)
            drawerEdge.frame = CGRect(x: dw - px, y: 0, width: px, height: view.bounds.height)
            applyDrawerProgress(drawerProgress)
        }
    }

    static func nav(_ root: UIViewController) -> UINavigationController {
        let nav = UINavigationController(rootViewController: root)
        nav.navigationBar.prefersLargeTitles = true
        nav.navigationBar.largeTitleTextAttributes = [.font: Fonts.ui(.sansSemibold, 28), .foregroundColor: Palette.text]
        nav.navigationBar.titleTextAttributes = [.font: Fonts.ui(.sansSemibold, 17), .foregroundColor: Palette.text]
        nav.navigationBar.tintColor = Palette.text
        return nav
    }

    func bottomBarFrame(in window: UIWindow) -> CGRect? {
        guard drawerOpen else { return nil }
        return sessionsList.drawerFooterFrame(in: window)
    }

    // MARK: - Drawer state & gestures

    var isDrawerOpen: Bool { drawerOpen }

    func setDrawerOpen(_ open: Bool, animated: Bool = true, completion: (() -> Void)? = nil) {
        if open {
            view.endEditing(true)
            drawerNav.popToRootViewController(animated: false)
        } else {
            sessionsList.endSearchIfEmpty()
        }
        drawerOpen = open
        let target: CGFloat = open ? 1 : 0
        let apply = {
            self.applyDrawerProgress(target)
        }
        let finish: (Bool) -> Void = { _ in
            self.syncAccessibility()
            self.setNeedsStatusBarAppearanceUpdate()
            completion?()
        }
        guard animated, view.window != nil, !UIAccessibility.isReduceMotionEnabled else {
            apply()
            finish(true)
            return
        }
        UIView.animate(
            withDuration: open ? 0.34 : 0.28,
            delay: 0,
            usingSpringWithDamping: 0.92,
            initialSpringVelocity: 0.4,
            options: [.beginFromCurrentState, .allowUserInteraction],
            animations: apply,
            completion: finish
        )
    }

    func toggleDrawer() {
        setDrawerOpen(!drawerOpen, animated: true)
    }

    private func applyDrawerProgress(_ p: CGFloat) {
        let clamped = max(0, min(1, p))
        drawerProgress = clamped
        let dw = drawerWidth
        drawerContainer.transform = CGAffineTransform(translationX: -dw * (1 - clamped), y: 0)
        drawerContainer.layer.shadowOpacity = Float(0.28 * clamped)
        scrim.alpha = clamped
        scrim.isUserInteractionEnabled = clamped > 0.01
    }

    private func syncAccessibility() {
        canvasNav.view.accessibilityElementsHidden = drawerOpen
        drawerContainer.accessibilityElementsHidden = !drawerOpen
        scrim.isAccessibilityElement = drawerOpen
        scrim.accessibilityLabel = "Close Threads and Spaces"
        scrim.accessibilityIdentifier = "drawer-scrim"
    }

    @objc private func handleScrimTap() {
        setDrawerOpen(false, animated: true)
    }

    @objc private func handleEdgePan(_ g: UIScreenEdgePanGestureRecognizer) {
        let dw = max(1, drawerWidth)
        let tx = g.translation(in: view).x
        let vx = g.velocity(in: view).x
        switch g.state {
        case .began:
            view.endEditing(true)
        case .changed:
            applyDrawerProgress(tx / dw)
        case .ended, .cancelled:
            let open = vx > 380 || (vx >= -250 && drawerProgress > 0.35)
            setDrawerOpen(open, animated: true)
        default:
            break
        }
    }

    @objc private func handleClosePan(_ g: UIPanGestureRecognizer) {
        let dw = max(1, drawerWidth)
        let tx = g.translation(in: view).x
        let vx = g.velocity(in: view).x
        switch g.state {
        case .changed:
            applyDrawerProgress(1 + min(0, tx) / dw)
        case .ended, .cancelled:
            let open = vx > 250 || (vx >= -360 && drawerProgress > 0.65)
            setDrawerOpen(open, animated: true)
        default:
            break
        }
    }

    func gestureRecognizerShouldBegin(_ g: UIGestureRecognizer) -> Bool {
        if g === edgePan {
            return !drawerOpen && canvasNav.viewControllers.count == 1 && presentedViewController == nil
        }
        if g === closePan {
            guard drawerOpen, drawerNav.viewControllers.count == 1, presentedViewController == nil else { return false }
            let v = closePan.velocity(in: view)
            return v.x < -20 && abs(v.x) > abs(v.y) * 1.2
        }
        return true
    }

    // MARK: - Canvas chrome

    private func makeSidebarButton() -> UIBarButtonItem {
        let item = UIBarButtonItem(
            image: UIImage(systemName: "sidebar.left"),
            primaryAction: UIAction { [weak self] _ in self?.toggleDrawer() }
        )
        item.accessibilityLabel = "Threads and Spaces"
        item.accessibilityIdentifier = "sidebar-toggle"
        return item
    }

    private func makeVoiceButton() -> UIBarButtonItem {
        let voice = app.voice
        let live = voice.live
        let item = UIBarButtonItem(
            title: nil,
            image: UIImage(systemName: live ? "waveform.circle.fill" : "waveform"),
            primaryAction: UIAction { [weak self] _ in
                guard let self else { return }
                self.openVoice(app: self.app, source: nil)
            },
            menu: live ? nil : voiceMenu(app: app)
        )
        item.tintColor = live ? Palette.accent : Palette.secondary
        item.accessibilityLabel = live ? "Voice call" : "Talk to Codex"
        item.accessibilityIdentifier = live ? "voice-live" : "canvas-voice"
        return item
    }

    private func syncCanvasChrome() {
        guard let root = canvasNav.viewControllers.first else { return }
        if root.navigationItem.leftBarButtonItem?.accessibilityIdentifier != "sidebar-toggle" {
            root.navigationItem.leftBarButtonItem = makeSidebarButton()
        }
        if root is NewSessionViewController {
            let showVoice = app.voice.live || app.voice.available
            root.navigationItem.rightBarButtonItem = showVoice ? makeVoiceButton() : nil
        }
    }

    func navigationController(_ navigationController: UINavigationController, willShow viewController: UIViewController, animated: Bool) {
        if navigationController === canvasNav, viewController === canvasNav.viewControllers.first {
            syncCanvasChrome()
        }
    }

    // MARK: - Routing

    func showDraft(prompt: String?, focus: Bool) {
        sessionsList.currentThreadId = nil
        if prompt == nil, let existing = canvasNav.viewControllers.first as? NewSessionViewController, canvasNav.viewControllers.count == 1 {
            setDrawerOpen(false, animated: true) { [weak self] in
                if focus, self?.drawerOpen == false, self?.canvasNav.topViewController === existing { existing.focusComposer() }
            }
            return
        }
        let draft = NewSessionViewController(app: app, prompt: prompt, embedded: true) { [weak self] threadId, handoff in
            self?.openSession(threadId, handoff: handoff)
        }
        let focusAfterClose = focus && drawerOpen
        draft.focusOnAppear = focus && !focusAfterClose
        canvasNav.setViewControllers([draft], animated: false)
        syncCanvasChrome()
        setDrawerOpen(false, animated: true) { [weak self] in
            if focusAfterClose, self?.drawerOpen == false, self?.canvasNav.topViewController === draft { draft.focusComposer() }
        }
    }

    func presentNewSession(prompt: String? = nil) {
        if presentedViewController != nil { dismiss(animated: false) }
        showDraft(prompt: prompt, focus: true)
    }

    func presentNewSpace() {
        let vc = NewSpaceViewController(app: app) { [weak self] spaceId in
            self?.openSession(spaceId)
        }
        let nav = UINavigationController(rootViewController: vc)
        nav.modalPresentationStyle = .pageSheet
        if let sheet = nav.sheetPresentationController {
            sheet.detents = [.large()]
            sheet.prefersGrabberVisible = true
        }
        present(nav, animated: true)
    }

    func showThreadsDrawer() {
        if presentedViewController != nil { dismiss(animated: false) }
        setDrawerOpen(true, animated: true)
    }

    func showSettings() {
        if presentedViewController != nil { dismiss(animated: false) }
        if canvasNav.topViewController is MoreViewController {
            setDrawerOpen(false, animated: true)
            return
        }
        setDrawerOpen(false, animated: true)
        let more = MoreViewController(app: app)
        more.hidesBottomBarWhenPushed = true
        canvasNav.pushViewController(more, animated: true)
    }

    func showSearch() {
        if presentedViewController != nil { dismiss(animated: false) }
        setDrawerOpen(true, animated: true) { [weak self] in
            self?.sessionsList.activateSearch()
        }
    }

    func openSession(_ threadId: String, handoff: DraftHandoff?) {
        guard let handoff, let window = view.window else { return openSession(threadId) }
        guard let session = SessionViewController(app: app, threadId: threadId) else {
            return showSessionOpenError()
        }
        sessionsList.currentThreadId = threadId
        UIView.performWithoutAnimation {
            setDrawerOpen(false, animated: false)
            canvasNav.setViewControllers([session], animated: false)
            syncCanvasChrome()
            view.layoutIfNeeded()
            session.prepareArrival()
        }
        DraftHandoffAnimator.run(handoff, into: session, window: window)
    }

    func popToFrontPage() {
        showDraft(prompt: nil, focus: false)
    }

    func adoptSession(_ session: SessionViewController) {
        sessionsList.currentThreadId = session.threadId
        canvasNav.setViewControllers([session], animated: false)
        syncCanvasChrome()
        setDrawerOpen(false, animated: false)
    }

    func releaseSession() -> SessionViewController? {
        guard let session = canvasNav.viewControllers.first(where: { ($0 as? SessionViewController)?.isCompanion == false }) as? SessionViewController else {
            return nil
        }
        session.relocating = true
        showDraft(prompt: nil, focus: false)
        return session
    }

    func showSessionOpenError() {
        if presentedViewController != nil { dismiss(animated: false) }
        view.endEditing(true)
        showDraft(prompt: nil, focus: false)
        view.layoutIfNeeded()
        Toast.show("Couldn't open thread. Try again.", in: view.window)
    }

    func openSession(_ threadId: String) {
        if let current = canvasNav.viewControllers.first as? SessionViewController,
           current.threadId == threadId,
           canvasNav.viewControllers.count == 1 {
            setDrawerOpen(false, animated: true)
            return
        }
        guard let session = SessionViewController(app: app, threadId: threadId) else {
            return showSessionOpenError()
        }
        if presentedViewController != nil { dismiss(animated: true) }
        sessionsList.currentThreadId = threadId
        canvasNav.setViewControllers([session], animated: false)
        syncCanvasChrome()
        setDrawerOpen(false, animated: true)
    }
}

extension UIViewController {
    var mainShell: MainTabController? {
        var ancestor = parent
        while let current = ancestor {
            if let shell = current as? MainTabController { return shell }
            ancestor = current.parent
        }
        return nil
    }
}

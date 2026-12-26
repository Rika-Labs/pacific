import UIKit

class SessionListController: UIViewController, UICollectionViewDelegate {
    enum Item: Hashable {
        case folder(String)
        case session(String)
        case header(String)
        case more(String)
        case action(String)
    }

    let app: AppModel
    var collectionView: UICollectionView!
    var dataSource: UICollectionViewDiffableDataSource<String, Item>!
    private(set) var sessions: [String: SessionRowVM] = [:]
    private(set) var folders: [String: FolderRowVM] = [:]
    private var headers: [String: String] = [:]
    private var sectionMeta: [String: SectionMeta] = [:]
    private var actionRows: [String: (title: String, symbol: String)] = [:]
    private var token: AnyObject?
    var reorderable = false
    var archivedRows = false
    var currentThreadId: String? {
        didSet {
            guard oldValue != currentThreadId, dataSource != nil else { return }
            var s = dataSource.snapshot()
            let ids = Set([oldValue, currentThreadId].compactMap { $0 })
            s.reconfigureItems(s.itemIdentifiers.filter { if case let .session(id) = $0 { return ids.contains(id) } else { return false } })
            dataSource.apply(s, animatingDifferences: false)
        }
    }
    var collapsible = false
    var movesAcrossSections = false
    private(set) var collapsed = Set(UserDefaults.standard.stringArray(forKey: "collapsedSections") ?? [])
    private(set) var openShelves = Set(UserDefaults.standard.stringArray(forKey: ActivityList.Keys.openShelves) ?? [])
    private var headerStates: [String: SectionHeaderCell.State] = [:]

    struct SectionMeta {
        var collapsible: Bool = true
        var showRule: Bool = true
        var showCount: Bool = false
        var hideProjectOnRows: Bool = false
        var addSymbol: String? = nil
        var addIdentifier: String? = nil
        var addLabel: String? = nil
    }

    struct SectionSpec {
        let id: String
        let header: String?
        var folders: [FolderRowVM] = []
        var sessions: [SessionRowVM] = []
        var actions: [(id: String, title: String, symbol: String)] = []
        var meta = SectionMeta()
    }

    init(app: AppModel) {
        self.app = app
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.background
        var config = UICollectionLayoutListConfiguration(appearance: .plain)
        config.backgroundColor = .clear
        config.showsSeparators = false
        config.leadingSwipeActionsConfigurationProvider = { [weak self] path in self?.leadingSwipe(path) }
        config.trailingSwipeActionsConfigurationProvider = { [weak self] path in self?.trailingSwipe(path) }
        let layout = UICollectionViewCompositionalLayout.list(using: config)
        collectionView = UICollectionView(frame: view.bounds, collectionViewLayout: layout)
        collectionView.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        collectionView.backgroundColor = .clear
        collectionView.delegate = self
        if movesAcrossSections {
            collectionView.dragDelegate = self
            collectionView.dropDelegate = self
            collectionView.dragInteractionEnabled = true
        }
        view.addSubview(collectionView)

        let sessionReg = UICollectionView.CellRegistration<SessionCell, String> { [weak self] cell, path, id in
            guard let self, let vm = self.sessions[id] else { return }
            let sections = self.dataSource.snapshot().sectionIdentifiers
            let secId = path.section < sections.count ? sections[path.section] : ""
            let hideProject = self.sectionMeta[secId]?.hideProjectOnRows ?? false
            cell.configure(vm, hideProject: hideProject)
            cell.isCurrent = id == self.currentThreadId
            cell.accessories = self.reorderable ? [.reorder(displayed: .whenEditing)] : []
        }
        let folderReg = UICollectionView.CellRegistration<FolderCell, String> { [weak self] cell, _, id in
            guard let vm = self?.folders[id] else { return }
            cell.configure(vm)
        }
        let headerReg = UICollectionView.CellRegistration<UICollectionViewListCell, String> { [weak self] cell, _, id in
            var c = UIListContentConfiguration.plainHeader()
            c.text = self?.headers[id]
            c.textProperties.font = Fonts.ui(.sansMedium, 13)
            c.textProperties.color = Palette.secondary
            c.directionalLayoutMargins = NSDirectionalEdgeInsets(top: 16, leading: 20, bottom: 6, trailing: 20)
            cell.contentConfiguration = c
            var bg = UIBackgroundConfiguration.clear()
            bg.backgroundColor = .clear
            cell.backgroundConfiguration = bg
        }
        let moreReg = UICollectionView.CellRegistration<UICollectionViewListCell, String> { [weak self] cell, _, id in
            var c = UIListContentConfiguration.cell()
            c.text = "Show \(self?.moreCount(id) ?? 0) more"
            c.textProperties.font = Fonts.ui(.sansMedium, TypeScale.size(13.5))
            c.textProperties.color = Palette.secondary
            c.directionalLayoutMargins = NSDirectionalEdgeInsets(top: 8, leading: 20, bottom: 8, trailing: 20)
            cell.contentConfiguration = c
            var bg = UIBackgroundConfiguration.listCell()
            bg.backgroundColor = .clear
            cell.backgroundConfiguration = bg
            cell.accessibilityIdentifier = "more-\(id)"
            cell.accessibilityTraits = .button
        }
        let actionReg = UICollectionView.CellRegistration<UICollectionViewListCell, String> { [weak self] cell, _, id in
            guard let info = self?.actionRows[id] else { return }
            var c = UIListContentConfiguration.cell()
            c.text = info.title
            c.textProperties.font = Fonts.ui(.sans, TypeScale.size(14.5))
            c.textProperties.color = Palette.text
            c.image = UIImage(systemName: info.symbol, withConfiguration: UIImage.SymbolConfiguration(pointSize: 13, weight: .medium))
            c.imageProperties.tintColor = Palette.secondary
            c.imageToTextPadding = 10
            c.directionalLayoutMargins = NSDirectionalEdgeInsets(top: 10, leading: 20, bottom: 10, trailing: 20)
            cell.contentConfiguration = c
            var bg = UIBackgroundConfiguration.listCell()
            bg.backgroundColor = .clear
            cell.backgroundConfiguration = bg
            cell.accessibilityIdentifier = "action-\(id)"
            cell.accessibilityTraits = .button
        }
        let sectionReg = UICollectionView.CellRegistration<SectionHeaderCell, String> { [weak self] cell, _, id in
            guard let self, let state = self.headerStates[id] else { return }
            cell.configure(state)
            cell.onAdd = { [weak self] in self?.handleHeaderAdd(id) }
        }
        dataSource = UICollectionViewDiffableDataSource(collectionView: collectionView) { [weak self] cv, path, item in
            switch item {
            case let .session(id): cv.dequeueConfiguredReusableCell(using: sessionReg, for: path, item: id)
            case let .folder(id): cv.dequeueConfiguredReusableCell(using: folderReg, for: path, item: id)
            case let .header(id) where self?.collapsible == true: cv.dequeueConfiguredReusableCell(using: sectionReg, for: path, item: id)
            case let .header(id): cv.dequeueConfiguredReusableCell(using: headerReg, for: path, item: id)
            case let .more(id): cv.dequeueConfiguredReusableCell(using: moreReg, for: path, item: id)
            case let .action(id): cv.dequeueConfiguredReusableCell(using: actionReg, for: path, item: id)
            }
        }
        token = app.observe { [weak self] in self?.reload(animated: true) }
        reload(animated: false)
        registerForTraitChanges([UITraitPreferredContentSizeCategory.self]) { (self: SessionListController, _) in
            var s = self.dataSource.snapshot()
            s.reconfigureItems(s.itemIdentifiers)
            self.dataSource.apply(s, animatingDifferences: false)
            self.collectionView.collectionViewLayout.invalidateLayout()
        }
        let refresh = UIRefreshControl()
        refresh.addAction(UIAction { [weak self, weak refresh] _ in
            guard let self else { return refresh?.endRefreshing() ?? () }
            self.app.refresh { refresh?.endRefreshing() }
        }, for: .valueChanged)
        refresh.accessibilityIdentifier = "pull-to-refresh"
        collectionView.refreshControl = refresh
    }

    func buildSections() -> [SectionSpec] { [] }

    func handleHeaderAdd(_ id: String) {}
    func handleAction(_ id: String) {}

    func reload(animated: Bool) {
        let sections = buildSections()
        var snapshot = NSDiffableDataSourceSnapshot<String, Item>()
        var nextSessions: [String: SessionRowVM] = [:]
        var nextFolders: [String: FolderRowVM] = [:]
        var nextMeta: [String: SectionMeta] = [:]
        var nextActions: [String: (title: String, symbol: String)] = [:]
        var changed: [Item] = []
        for s in sections {
            snapshot.appendSections([s.id])
            nextMeta[s.id] = s.meta
            var items: [Item] = []
            if let header = s.header {
                headers[s.id] = header
                items.append(.header(s.id))
                if collapsible {
                    let canCollapse = s.meta.collapsible
                    let folded = canCollapse && isCollapsed(s.id)
                    let state = SectionHeaderCell.State(
                        id: s.id,
                        title: header,
                        count: s.sessions.count,
                        collapsed: folded,
                        collapsible: canCollapse,
                        showRule: s.meta.showRule,
                        showCount: s.meta.showCount,
                        addSymbol: s.meta.addSymbol,
                        addIdentifier: s.meta.addIdentifier,
                        addLabel: s.meta.addLabel
                    )
                    if let old = headerStates[s.id], old != state { changed.append(.header(s.id)) }
                    headerStates[s.id] = state
                    if folded {
                        snapshot.appendItems(items, toSection: s.id)
                        continue
                    }
                }
            }
            for f in s.folders {
                if folders[f.id] != nil, folders[f.id] != f { changed.append(.folder(f.id)) }
                nextFolders[f.id] = f
                items.append(.folder(f.id))
            }
            for r in s.sessions where nextSessions[r.id] == nil {
                if let old = sessions[r.id], old != r { changed.append(.session(r.id)) }
                nextSessions[r.id] = r
                items.append(.session(r.id))
            }
            for a in s.actions {
                nextActions[a.id] = (a.title, a.symbol)
                items.append(.action(a.id))
            }
            if moreCount(s.id) > 0 {
                items.append(.more(s.id))
                changed.append(.more(s.id))
            }
            snapshot.appendItems(items, toSection: s.id)
        }
        sessions = nextSessions
        folders = nextFolders
        sectionMeta = nextMeta
        actionRows = nextActions
        let present = Set(snapshot.itemIdentifiers)
        snapshot.reconfigureItems(changed.filter { present.contains($0) })
        dataSource.apply(snapshot, animatingDifferences: animated && view.window != nil)
    }

    func listDidScroll(_ scrollView: UIScrollView) {}

    func scrollViewDidScroll(_ scrollView: UIScrollView) {
        listDidScroll(scrollView)
    }

    func collectionView(_ collectionView: UICollectionView, didSelectItemAt indexPath: IndexPath) {
        collectionView.deselectItem(at: indexPath, animated: true)
        switch dataSource.itemIdentifier(for: indexPath) {
        case let .session(id):
            openSession(id)
        case let .folder(id):
            openFolder(id)
        case let .header(id) where collapsible && (sectionMeta[id]?.collapsible ?? true):
            toggleSection(id)
        case let .more(id):
            showMore(id)
        case let .action(id):
            handleAction(id)
        default:
            break
        }
    }

    func collectionView(_ collectionView: UICollectionView, shouldSelectItemAt indexPath: IndexPath) -> Bool {
        if case let .header(id) = dataSource.itemIdentifier(for: indexPath) {
            return collapsible && (sectionMeta[id]?.collapsible ?? true)
        }
        return true
    }

    func toggleSection(_ id: String) {
        setCollapsed(id, !isCollapsed(id))
        UISelectionFeedbackGenerator().selectionChanged()
        reload(animated: true)
    }

    func isCollapsed(_ id: String) -> Bool {
        ActivityList.Section.shelves.contains(id) ? !openShelves.contains(id) : collapsed.contains(id)
    }

    func setCollapsed(_ id: String, _ folded: Bool) {
        if ActivityList.Section.shelves.contains(id) {
            if folded { openShelves.remove(id) } else { openShelves.insert(id) }
            UserDefaults.standard.set(Array(openShelves), forKey: ActivityList.Keys.openShelves)
        } else {
            if folded { collapsed.insert(id) } else { collapsed.remove(id) }
            UserDefaults.standard.set(Array(collapsed), forKey: "collapsedSections")
        }
    }

    func moreCount(_ id: String) -> Int { 0 }

    func showMore(_ id: String) {}

    func headerMenu(_ id: String) -> UIMenu? { nil }

    func dropTarget(_ id: String) -> SessionDropTarget? { nil }

    func openSession(_ id: String) {
        if let split = splitViewController as? SplitRootController, !split.isCollapsed {
            split.openSession(id)
            return
        }
        if let mainShell {
            mainShell.openSession(id)
            return
        }
        guard let session = SessionViewController(app: app, threadId: id) else {
            mainShell?.showSessionOpenError()
            return
        }
        navigationController?.pushViewController(session, animated: true)
    }

    func openFolder(_ id: String) {
        guard let f = folders[id] ?? app.frontPage.folders.first(where: { $0.id == id }) else { return }
        navigationController?.pushViewController(FolderViewController(app: app, folder: f), animated: true)
    }

    private func sessionId(_ path: IndexPath) -> String? {
        if case let .session(id) = dataSource.itemIdentifier(for: path) { return id }
        return nil
    }

    private func isArchivedRow(_ path: IndexPath) -> Bool {
        if archivedRows { return true }
        let sections = dataSource.snapshot().sectionIdentifiers
        return path.section < sections.count && sections[path.section] == ActivityList.Section.archived
    }

    private func leadingSwipe(_ path: IndexPath) -> UISwipeActionsConfiguration? {
        guard !isArchivedRow(path), let id = sessionId(path), let vm = sessions[id], !vm.isSpace else { return nil }
        let pin = UIContextualAction(style: .normal, title: vm.pinned ? "Unpin" : "Pin") { [weak self] _, _, done in
            self?.app.setPinned(id, !vm.pinned)
            done(true)
        }
        pin.image = UIImage(systemName: vm.pinned ? "pin.slash.fill" : "pin.fill")
        pin.backgroundColor = Palette.accent
        return UISwipeActionsConfiguration(actions: [pin])
    }

    private func trailingSwipe(_ path: IndexPath) -> UISwipeActionsConfiguration? {
        guard let id = sessionId(path) else { return nil }
        if isArchivedRow(path) {
            let restore = UIContextualAction(style: .normal, title: "Unarchive") { [weak self] _, _, done in
                self?.app.unarchive(id)
                done(true)
            }
            restore.image = UIImage(systemName: "tray.and.arrow.up.fill")
            restore.backgroundColor = Palette.accent
            return UISwipeActionsConfiguration(actions: [restore])
        }
        let archive = UIContextualAction(style: .destructive, title: "Archive") { [weak self] _, _, done in
            self?.app.archive(id)
            done(true)
        }
        archive.image = UIImage(systemName: "archivebox.fill")
        archive.backgroundColor = Palette.secondary
        if let vm = sessions[id], vm.isSpace {
            return UISwipeActionsConfiguration(actions: [archive])
        }
        if app.activityOn, let vm = sessions[id] {
            let underWay = vm.status == .working
            if vm.sleepUntil != nil {
                let wake = UIContextualAction(style: .normal, title: "Wake") { [weak self] _, _, done in
                    self?.app.wake(id)
                    done(true)
                }
                wake.image = UIImage(systemName: "sun.max.fill")
                wake.backgroundColor = .systemOrange
                return UISwipeActionsConfiguration(actions: underWay ? [wake] : [archive, wake])
            }
            let sleep = UIContextualAction(style: .normal, title: "Sleep") { [weak self] _, view, done in
                self?.presentSleepSheet(id, from: view)
                done(true)
            }
            sleep.image = UIImage(systemName: "moon.fill")
            sleep.backgroundColor = .systemIndigo
            return UISwipeActionsConfiguration(actions: underWay ? [sleep] : [archive, sleep])
        }
        let move = UIContextualAction(style: .normal, title: "Move") { [weak self] _, view, done in
            self?.presentMoveMenu(id, from: view)
            done(true)
        }
        move.image = UIImage(systemName: "folder.fill")
        move.backgroundColor = UIColor(hex: 0x5E6AD2)
        return UISwipeActionsConfiguration(actions: [archive, move])
    }

    func collectionView(_ collectionView: UICollectionView, contextMenuConfigurationForItemsAt indexPaths: [IndexPath], point: CGPoint) -> UIContextMenuConfiguration? {
        if let path = indexPaths.first, case let .header(id) = dataSource.itemIdentifier(for: path), let menu = headerMenu(id) {
            return UIContextMenuConfiguration(identifier: nil, previewProvider: nil) { _ in menu }
        }
        guard let path = indexPaths.first, let id = sessionId(path), let vm = sessions[id] else { return nil }
        let archivedRow = isArchivedRow(path)
        return UIContextMenuConfiguration(identifier: id as NSString, previewProvider: nil) { [weak self] _ in
            guard let self else { return nil }
            if archivedRow {
                return UIMenu(children: [
                    UIAction(title: "Unarchive", image: UIImage(systemName: "tray.and.arrow.up")) { _ in self.app.unarchive(id) },
                    UIAction(title: "Rename…", image: UIImage(systemName: "pencil")) { _ in self.rename(id) },
                    self.deleteAction(id),
                ])
            }
            if vm.isSpace {
                return UIMenu(children: [
                    UIAction(title: "Rename…", image: UIImage(systemName: "pencil")) { _ in self.rename(id) },
                    UIAction(title: "Archive", image: UIImage(systemName: "archivebox")) { _ in self.app.archive(id) },
                    self.deleteAction(id),
                ])
            }
            if self.app.activityOn {
                var activity: [UIMenuElement] = [self.sleepMenu(vm)]
                if vm.canStopWaiting {
                    activity.append(UIAction(title: "Stop Waiting", image: UIImage(systemName: "xmark.circle")) { _ in self.app.stopWaiting(id) })
                }
                return UIMenu(children: [
                    UIAction(title: vm.pinned ? "Unpin" : "Pin", image: UIImage(systemName: vm.pinned ? "pin.slash" : "pin")) { _ in self.app.setPinned(id, !vm.pinned) },
                    UIAction(title: "Rename…", image: UIImage(systemName: "pencil")) { _ in self.rename(id) },
                    UIMenu(options: .displayInline, children: activity),
                    vm.status == .working
                        ? UIAction(title: "Archive", subtitle: "Stop it first: its agent is still working", image: UIImage(systemName: "archivebox"), attributes: .disabled) { _ in }
                        : UIAction(title: "Archive", image: UIImage(systemName: "archivebox")) { _ in self.app.archive(id) },
                    self.deleteAction(id),
                ])
            }
            return UIMenu(children: [
                UIAction(title: vm.pinned ? "Unpin" : "Pin", image: UIImage(systemName: vm.pinned ? "pin.slash" : "pin")) { _ in self.app.setPinned(id, !vm.pinned) },
                self.moveMenu(id),
                UIAction(title: "Rename…", image: UIImage(systemName: "pencil")) { _ in self.rename(id) },
                UIAction(title: "Archive", image: UIImage(systemName: "archivebox")) { _ in self.app.archive(id) },
                self.deleteAction(id),
            ])
        }
    }

    func sleepMenu(_ vm: SessionRowVM) -> UIMenuElement {
        let id = vm.id
        if vm.sleepUntil != nil {
            return UIAction(title: "Wake", image: UIImage(systemName: "sun.max")) { [weak self] _ in self?.app.wake(id) }
        }
        var times: [UIMenuElement] = ActivityList.presets(now: Date()).map { p in
            UIAction(title: p.title, subtitle: p.detail) { [weak self] _ in self?.app.sleep(id, until: p.until) }
        }
        times.append(UIMenu(options: .displayInline, children: [
            UIAction(title: "Custom…", image: UIImage(systemName: "calendar")) { [weak self] _ in self?.presentCustomSleep(id) },
        ]))
        return UIMenu(title: "Sleep", image: UIImage(systemName: "moon"), children: times)
    }

    func presentSleepSheet(_ id: String, from view: UIView) {
        let sheet = UIAlertController(title: "Sleep Until", message: nil, preferredStyle: .actionSheet)
        for p in ActivityList.presets(now: Date()) {
            sheet.addAction(UIAlertAction(title: "\(p.title) · \(p.detail)", style: .default) { [weak self] _ in self?.app.sleep(id, until: p.until) })
        }
        sheet.addAction(UIAlertAction(title: "Custom…", style: .default) { [weak self] _ in self?.presentCustomSleep(id) })
        sheet.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        sheet.popoverPresentationController?.sourceView = view
        present(sheet, animated: true)
    }

    func presentCustomSleep(_ id: String) {
        let picker = SleepPickerViewController(title: sessions[id]?.title) { [weak self] until in
            self?.app.sleep(id, until: until)
        }
        present(UINavigationController(rootViewController: picker), animated: true)
    }

    private func deleteAction(_ id: String) -> UIAction {
        UIAction(title: "Delete", image: UIImage(systemName: "trash"), attributes: .destructive) { [weak self] _ in
            self?.confirmDelete(app: self?.app, id) {}
        }
    }

    func moveMenu(_ id: String) -> UIMenu {
        var items: [UIMenuElement] = app.frontPage.folders.filter { $0.id != "pinned" }.map { f in
            UIAction(title: f.name, image: UIImage(systemName: "folder")) { [weak self] _ in self?.app.move(id, toSection: f.id) }
        }
        items.append(UIAction(title: "No Section", image: UIImage(systemName: "tray")) { [weak self] _ in self?.app.move(id, toSection: nil) })
        items.append(UIAction(title: "New Section…", image: UIImage(systemName: "folder.badge.plus")) { [weak self] _ in
            self?.promptForSection { name in self?.app.createSection(name) }
        })
        return UIMenu(title: "Move to Section", image: UIImage(systemName: "folder"), children: items)
    }

    private func presentMoveMenu(_ id: String, from view: UIView) {
        let sheet = UIAlertController(title: "Move to Section", message: nil, preferredStyle: .actionSheet)
        for f in app.frontPage.folders where f.id != "pinned" {
            sheet.addAction(UIAlertAction(title: f.name, style: .default) { [weak self] _ in self?.app.move(id, toSection: f.id) })
        }
        sheet.addAction(UIAlertAction(title: "No Section", style: .default) { [weak self] _ in self?.app.move(id, toSection: nil) })
        sheet.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        sheet.popoverPresentationController?.sourceView = view
        present(sheet, animated: true)
    }

    func promptForSection(_ done: @escaping (String) -> Void) {
        let alert = UIAlertController(title: "New Section", message: nil, preferredStyle: .alert)
        alert.addTextField { $0.placeholder = "Name"; $0.autocapitalizationType = .words }
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        alert.addAction(UIAlertAction(title: "Create", style: .default) { _ in
            let name = alert.textFields?.first?.text?.trimmingCharacters(in: .whitespaces) ?? ""
            if !name.isEmpty { done(name) }
        })
        present(alert, animated: true)
    }

    private func rename(_ id: String) {
        let isSpace = sessions[id]?.isSpace == true
        let alert = UIAlertController(title: isSpace ? "Rename Space" : "Rename Thread", message: nil, preferredStyle: .alert)
        alert.addTextField { [weak self] in $0.text = self?.sessions[id]?.title }
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        alert.addAction(UIAlertAction(title: "Rename", style: .default) { [weak self] _ in
            let title = alert.textFields?.first?.text?.trimmingCharacters(in: .whitespaces) ?? ""
            if !title.isEmpty { self?.app.rename(id, title) }
        })
        present(alert, animated: true)
    }
}

enum SessionDropTarget: Equatable {
    case pinned
    case section(String)
    case recent
}

extension SessionListController: UICollectionViewDragDelegate, UICollectionViewDropDelegate {
    func collectionView(_ collectionView: UICollectionView, itemsForBeginning session: UIDragSession, at indexPath: IndexPath) -> [UIDragItem] {
        guard let id = sessionId(indexPath),
              sessions[id]?.isSpace != true,
              dropTarget(listSection(of: indexPath)) != nil
        else { return [] }
        let item = UIDragItem(itemProvider: NSItemProvider())
        item.localObject = id
        return [item]
    }

    func collectionView(_ collectionView: UICollectionView, canHandle session: UIDropSession) -> Bool {
        session.localDragSession?.items.first?.localObject is String
    }

    func collectionView(_ collectionView: UICollectionView, dropSessionDidUpdate session: UIDropSession, withDestinationIndexPath destinationIndexPath: IndexPath?) -> UICollectionViewDropProposal {
        guard let id = session.localDragSession?.items.first?.localObject as? String,
              let path = destinationIndexPath,
              let slot = dropSlot(for: id, at: path)
        else { return UICollectionViewDropProposal(operation: .cancel) }
        if slot.target == .recent, currentTarget(of: id) == .recent {
            return UICollectionViewDropProposal(operation: .cancel)
        }
        return UICollectionViewDropProposal(operation: .move, intent: .insertAtDestinationIndexPath)
    }

    func collectionView(_ collectionView: UICollectionView, performDropWith coordinator: UICollectionViewDropCoordinator) {
        guard let item = coordinator.items.first,
              let id = item.dragItem.localObject as? String,
              let path = coordinator.destinationIndexPath,
              let slot = dropSlot(for: id, at: path)
        else { return }
        let source = currentTarget(of: id)
        if slot.target == .recent, source == .recent { return }
        var snapshot = dataSource.snapshot()
        let section = snapshot.sectionIdentifiers[path.section]
        if isCollapsed(section) { setCollapsed(section, false) }
        snapshot.deleteItems([.session(id)])
        if slot.index > 0 {
            snapshot.insertItems([.session(id)], afterItem: slot.items[slot.index - 1])
        } else if let first = slot.items.first {
            snapshot.insertItems([.session(id)], beforeItem: first)
        } else {
            snapshot.appendItems([.session(id)], toSection: section)
        }
        dataSource.apply(snapshot, animatingDifferences: false)
        coordinator.drop(item.dragItem, toItemAt: IndexPath(item: slot.index, section: path.section))
        UISelectionFeedbackGenerator().selectionChanged()

        switch slot.target {
        case .pinned:
            if source == .pinned {
                app.movePin(id, after: slot.after, before: slot.before)
            } else {
                app.pin(id, after: slot.after, before: slot.before)
            }
        case let .section(sectionId):
            app.place(id, inSection: sectionId, after: slot.after, before: slot.before)
        case .recent:
            if source == .pinned {
                app.setPinned(id, false)
            } else {
                app.move(id, toSection: nil)
            }
        }
    }

    private func listSection(of path: IndexPath) -> String {
        dataSource.snapshot().sectionIdentifiers[path.section]
    }

    private func currentTarget(of id: String) -> SessionDropTarget? {
        dataSource.snapshot().sectionIdentifier(containingItem: .session(id)).flatMap(dropTarget)
    }

    private func dropSlot(for id: String, at path: IndexPath) -> (target: SessionDropTarget, items: [Item], index: Int, after: String?, before: String?)? {
        let snapshot = dataSource.snapshot()
        guard path.section < snapshot.numberOfSections else { return nil }
        let section = snapshot.sectionIdentifiers[path.section]
        guard let target = dropTarget(section) else { return nil }
        let items = snapshot.itemIdentifiers(inSection: section).filter { $0 != .session(id) }
        let headed: Int
        if case .header = items.first { headed = 1 } else { headed = 0 }
        if path.item < headed { return nil }
        let index = min(path.item, items.count)
        func session(_ item: Item?) -> String? {
            if case let .session(id) = item { return id }
            return nil
        }
        let after = index > 0 ? session(items[index - 1]) : nil
        let before = index < items.count ? session(items[index]) : nil
        return (target, items, index, after, before)
    }
}

class SessionsViewController: SessionListController, UITextFieldDelegate {
    var query = "" { didSet { if query != oldValue { reload(animated: true) } } }
    var inDrawer = false
    var onOpenSettings: (() -> Void)?
    var onNewThread: (() -> Void)?
    var onNewSpace: (() -> Void)?

    private let wallpaper = WallpaperView()
    private let drawerHeader = UIView()
    private let drawerTitle = UILabel()
    private let drawerOptions = UIButton(type: .system)
    private let drawerSettings = UIButton(type: .system)
    private let drawerSearchWrap = UIView()
    private let drawerSearchField = UITextField()
    private let drawerSearchClear = UIButton(type: .system)
    private let drawerFooter = UIView()
    private let footerFade = EdgeFadeOverlay()
    private let footerSearchBtn = Glass.circleButton(symbol: "magnifyingglass", size: 42, pointSize: 16)
    private let footerVoiceBtn = Glass.circleButton(symbol: "waveform", size: 42, pointSize: 16)
    private let footerComposeBtn = UIButton(type: .system)
    private var searchVisible = false
    private var voiceObserver: AnyObject?
    private var appObserver: AnyObject?

    override func viewDidLoad() {
        collapsible = true
        movesAcrossSections = true
        super.viewDidLoad()
        view.backgroundColor = inDrawer ? Palette.drawer : Palette.background
        if !inDrawer {
            let backdrop = UIView()
            backdrop.addSubview(wallpaper)
            collectionView.backgroundView = backdrop
            title = "Threads"
            navigationItem.largeTitleDisplayMode = .always
            navigationItem.rightBarButtonItem = UIBarButtonItem(image: UIImage(systemName: "ellipsis"), menu: optionsMenu())
            navigationItem.rightBarButtonItem?.accessibilityIdentifier = "sessions-options"
        } else {
            title = "Threads"
            buildDrawerChrome()
        }
    }

    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        if inDrawer {
            navigationController?.setNavigationBarHidden(true, animated: animated)
        }
    }

    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        if inDrawer, navigationController?.topViewController !== self {
            navigationController?.setNavigationBarHidden(false, animated: animated)
        }
    }

    private func buildDrawerChrome() {
        drawerHeader.backgroundColor = Palette.drawer
        drawerHeader.translatesAutoresizingMaskIntoConstraints = false

        drawerTitle.text = "Threads"
        drawerTitle.font = Fonts.ui(.sansSemibold, 22)
        drawerTitle.textColor = Palette.text
        drawerTitle.accessibilityIdentifier = "drawer-title"
        drawerTitle.translatesAutoresizingMaskIntoConstraints = false

        var optCfg = UIButton.Configuration.plain()
        optCfg.image = UIImage(systemName: "ellipsis", withConfiguration: UIImage.SymbolConfiguration(pointSize: 16, weight: .medium))
        optCfg.baseForegroundColor = Palette.secondary
        drawerOptions.configuration = optCfg
        drawerOptions.menu = optionsMenu()
        drawerOptions.showsMenuAsPrimaryAction = true
        drawerOptions.accessibilityLabel = "Options"
        drawerOptions.accessibilityIdentifier = "sessions-options"
        drawerOptions.translatesAutoresizingMaskIntoConstraints = false

        var setCfg = UIButton.Configuration.filled()
        setCfg.image = UIImage(systemName: "gearshape", withConfiguration: UIImage.SymbolConfiguration(pointSize: 14, weight: .medium))
        setCfg.baseForegroundColor = Palette.secondary
        setCfg.baseBackgroundColor = Palette.controlFill
        setCfg.cornerStyle = .capsule
        drawerSettings.configuration = setCfg
        drawerSettings.addAction(UIAction { [weak self] _ in self?.onOpenSettings?() }, for: .touchUpInside)
        drawerSettings.accessibilityLabel = "Settings"
        drawerSettings.accessibilityIdentifier = "bottom-settings"
        drawerSettings.translatesAutoresizingMaskIntoConstraints = false

        drawerSearchWrap.backgroundColor = Palette.controlFill
        drawerSearchWrap.layer.cornerRadius = 12
        drawerSearchWrap.layer.cornerCurve = .continuous
        drawerSearchWrap.isHidden = true
        drawerSearchWrap.translatesAutoresizingMaskIntoConstraints = false

        drawerSearchField.font = Fonts.ui(.sans, 15)
        drawerSearchField.textColor = Palette.text
        drawerSearchField.tintColor = Palette.accent
        drawerSearchField.attributedPlaceholder = NSAttributedString(
            string: "Search threads & spaces",
            attributes: [.foregroundColor: Palette.tertiary, .font: Fonts.ui(.sans, 15)]
        )
        drawerSearchField.returnKeyType = .search
        drawerSearchField.autocorrectionType = .no
        drawerSearchField.delegate = self
        drawerSearchField.accessibilityIdentifier = "drawer-search"
        drawerSearchField.addTarget(self, action: #selector(searchFieldChanged), for: .editingChanged)
        drawerSearchField.translatesAutoresizingMaskIntoConstraints = false

        var clearCfg = UIButton.Configuration.plain()
        clearCfg.image = UIImage(systemName: "xmark.circle.fill", withConfiguration: UIImage.SymbolConfiguration(pointSize: 15, weight: .regular))
        clearCfg.baseForegroundColor = Palette.tertiary
        drawerSearchClear.configuration = clearCfg
        drawerSearchClear.accessibilityLabel = "Close search"
        drawerSearchClear.accessibilityIdentifier = "close"
        drawerSearchClear.addAction(UIAction { [weak self] _ in self?.setSearchVisible(false) }, for: .touchUpInside)
        drawerSearchClear.translatesAutoresizingMaskIntoConstraints = false

        drawerSearchWrap.addSubview(drawerSearchField)
        drawerSearchWrap.addSubview(drawerSearchClear)
        for v in [drawerTitle, drawerOptions, drawerSettings, drawerSearchWrap] as [UIView] {
            drawerHeader.addSubview(v)
        }
        view.addSubview(drawerHeader)

        footerFade.fadeColor = Palette.drawer
        footerFade.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(footerFade)

        drawerFooter.translatesAutoresizingMaskIntoConstraints = false
        footerSearchBtn.accessibilityLabel = "Search"
        footerSearchBtn.accessibilityIdentifier = "drawer-search-button"
        footerSearchBtn.addAction(UIAction { [weak self] _ in
            guard let self else { return }
            self.setSearchVisible(!self.searchVisible)
        }, for: .touchUpInside)

        footerVoiceBtn.accessibilityLabel = "Talk to Codex"
        footerVoiceBtn.accessibilityIdentifier = "bottom-voice"
        footerVoiceBtn.addAction(UIAction { [weak self] _ in
            guard let self else { return }
            self.openVoice(app: self.app, source: self.footerVoiceBtn)
        }, for: .touchUpInside)

        var composeCfg = UIButton.Configuration.filled()
        composeCfg.image = UIImage(systemName: "square.and.pencil", withConfiguration: UIImage.SymbolConfiguration(pointSize: 16, weight: .semibold))
        composeCfg.baseForegroundColor = Palette.background
        composeCfg.baseBackgroundColor = Palette.text
        composeCfg.cornerStyle = .capsule
        footerComposeBtn.configuration = composeCfg
        footerComposeBtn.accessibilityLabel = "New thread"
        footerComposeBtn.accessibilityIdentifier = "new-session"
        footerComposeBtn.addAction(UIAction { [weak self] _ in self?.onNewThread?() }, for: .touchUpInside)
        footerComposeBtn.translatesAutoresizingMaskIntoConstraints = false

        let footerStack = UIStackView(arrangedSubviews: [footerSearchBtn, footerVoiceBtn, footerComposeBtn])
        footerStack.axis = .horizontal
        footerStack.spacing = 10
        footerStack.alignment = .center
        footerStack.translatesAutoresizingMaskIntoConstraints = false
        drawerFooter.addSubview(footerStack)
        view.addSubview(drawerFooter)

        collectionView.translatesAutoresizingMaskIntoConstraints = false
        collectionView.keyboardDismissMode = .onDrag

        NSLayoutConstraint.activate([
            drawerHeader.topAnchor.constraint(equalTo: view.topAnchor),
            drawerHeader.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            drawerHeader.trailingAnchor.constraint(equalTo: view.trailingAnchor),

            drawerTitle.topAnchor.constraint(equalTo: view.safeAreaLayoutGuide.topAnchor, constant: 12),
            drawerTitle.leadingAnchor.constraint(equalTo: drawerHeader.leadingAnchor, constant: 20),

            drawerSettings.centerYAnchor.constraint(equalTo: drawerTitle.centerYAnchor),
            drawerSettings.trailingAnchor.constraint(equalTo: drawerHeader.trailingAnchor, constant: -16),
            drawerSettings.widthAnchor.constraint(equalToConstant: 32),
            drawerSettings.heightAnchor.constraint(equalToConstant: 32),

            drawerOptions.centerYAnchor.constraint(equalTo: drawerTitle.centerYAnchor),
            drawerOptions.trailingAnchor.constraint(equalTo: drawerSettings.leadingAnchor, constant: -4),
            drawerOptions.widthAnchor.constraint(equalToConstant: 34),
            drawerOptions.heightAnchor.constraint(equalToConstant: 34),

            drawerSearchWrap.topAnchor.constraint(equalTo: drawerTitle.bottomAnchor, constant: 12),
            drawerSearchWrap.leadingAnchor.constraint(equalTo: drawerHeader.leadingAnchor, constant: 16),
            drawerSearchWrap.trailingAnchor.constraint(equalTo: drawerHeader.trailingAnchor, constant: -16),
            drawerSearchWrap.heightAnchor.constraint(equalToConstant: 38),

            drawerSearchField.leadingAnchor.constraint(equalTo: drawerSearchWrap.leadingAnchor, constant: 12),
            drawerSearchField.centerYAnchor.constraint(equalTo: drawerSearchWrap.centerYAnchor),
            drawerSearchField.trailingAnchor.constraint(equalTo: drawerSearchClear.leadingAnchor, constant: -4),

            drawerSearchClear.trailingAnchor.constraint(equalTo: drawerSearchWrap.trailingAnchor, constant: -4),
            drawerSearchClear.centerYAnchor.constraint(equalTo: drawerSearchWrap.centerYAnchor),
            drawerSearchClear.widthAnchor.constraint(equalToConstant: 30),
            drawerSearchClear.heightAnchor.constraint(equalToConstant: 30),

            collectionView.topAnchor.constraint(equalTo: drawerHeader.bottomAnchor),
            collectionView.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            collectionView.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            collectionView.bottomAnchor.constraint(equalTo: view.bottomAnchor),

            footerComposeBtn.widthAnchor.constraint(equalToConstant: 42),
            footerComposeBtn.heightAnchor.constraint(equalToConstant: 42),

            footerStack.trailingAnchor.constraint(equalTo: drawerFooter.trailingAnchor, constant: -16),
            footerStack.topAnchor.constraint(equalTo: drawerFooter.topAnchor, constant: 8),
            footerStack.bottomAnchor.constraint(equalTo: drawerFooter.bottomAnchor, constant: -8),

            drawerFooter.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            drawerFooter.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            drawerFooter.bottomAnchor.constraint(equalTo: view.safeAreaLayoutGuide.bottomAnchor, constant: -4),

            footerFade.topAnchor.constraint(equalTo: drawerFooter.topAnchor, constant: -32),
            footerFade.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            footerFade.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            footerFade.bottomAnchor.constraint(equalTo: view.bottomAnchor),
        ])

        headerBottomCollapsed = drawerHeader.bottomAnchor.constraint(equalTo: drawerTitle.bottomAnchor, constant: 12)
        headerBottomExpanded = drawerHeader.bottomAnchor.constraint(equalTo: drawerSearchWrap.bottomAnchor, constant: 10)
        headerBottomCollapsed?.isActive = true

        collectionView.contentInset.bottom = 76
        collectionView.verticalScrollIndicatorInsets.bottom = 76

        let syncVoice = { [weak self] in
            guard let self else { return }
            let voice = self.app.voice
            let visible = voice.live || voice.available
            self.footerVoiceBtn.isHidden = !visible
            var cfg = self.footerVoiceBtn.configuration
            cfg?.image = UIImage(systemName: voice.live ? "waveform.circle.fill" : "waveform", withConfiguration: UIImage.SymbolConfiguration(pointSize: 16, weight: .medium))
            cfg?.baseForegroundColor = voice.live ? Palette.accent : Palette.text
            self.footerVoiceBtn.configuration = cfg
            self.footerVoiceBtn.menu = voice.live ? nil : voiceMenu(app: self.app)
            self.footerVoiceBtn.accessibilityLabel = voice.live ? "Voice call" : "Talk to Codex"
            self.footerVoiceBtn.accessibilityIdentifier = voice.live ? "voice-live" : "bottom-voice"
        }
        voiceObserver = app.voice.observe(syncVoice)
        appObserver = app.observe(syncVoice)
        syncVoice()
    }

    private var headerBottomCollapsed: NSLayoutConstraint?
    private var headerBottomExpanded: NSLayoutConstraint?

    func drawerFooterFrame(in window: UIWindow) -> CGRect? {
        guard inDrawer, drawerFooter.window != nil else { return nil }
        return drawerFooter.convert(drawerFooter.bounds, to: window)
    }

    func setSearchVisible(_ visible: Bool, animated: Bool = true) {
        searchVisible = visible
        drawerSearchWrap.isHidden = !visible
        headerBottomCollapsed?.isActive = !visible
        headerBottomExpanded?.isActive = visible
        if !visible {
            drawerSearchField.text = ""
            query = ""
            drawerSearchField.resignFirstResponder()
        }
        let layout = { self.view.layoutIfNeeded() }
        if animated, view.window != nil {
            UIView.animate(withDuration: 0.22, animations: layout) { _ in
                if visible && self.searchVisible && self.mainShell?.isDrawerOpen == true { self.drawerSearchField.becomeFirstResponder() }
            }
        } else {
            layout()
            if visible { drawerSearchField.becomeFirstResponder() }
        }
    }

    func endSearchIfEmpty() {
        drawerSearchField.resignFirstResponder()
        if inDrawer, searchVisible, query.trimmingCharacters(in: .whitespaces).isEmpty {
            setSearchVisible(false, animated: false)
        }
    }

    @objc private func searchFieldChanged() {
        query = drawerSearchField.text ?? ""
    }

    func textFieldShouldReturn(_ textField: UITextField) -> Bool {
        textField.resignFirstResponder()
        return true
    }

    func enableToolbarSearch() {
        guard !inDrawer, navigationItem.searchController == nil else { return }
        let search = UISearchController(searchResultsController: nil)
        search.searchResultsUpdater = self
        search.obscuresBackgroundDuringPresentation = false
        search.searchBar.placeholder = "Search threads & spaces"
        navigationItem.searchController = search
        navigationItem.preferredSearchBarPlacement = .integrated
        navigationItem.searchBarPlacementAllowsToolbarIntegration = true
        navigationItem.hidesSearchBarWhenScrolling = false
    }

    func activateSearch() {
        if inDrawer {
            setSearchVisible(true, animated: true)
            return
        }
        navigationItem.searchController?.isActive = true
        DispatchQueue.main.async { [weak self] in
            self?.navigationItem.searchController?.searchBar.becomeFirstResponder()
        }
    }

    override func handleHeaderAdd(_ id: String) {
        if ["threads-divider", "recent", ActivityList.Section.list].contains(id) {
            if let onNewThread { onNewThread() } else { router?.presentNewSession(prompt: nil) }
        } else if id == "spaces" {
            if let onNewSpace {
                onNewSpace()
            } else {
                router?.presentNewSpace()
            }
        }
    }

    override func handleAction(_ id: String) {
        switch id {
        case "drive", "automations":
            let show = { [weak self] in
                guard let self else { return }
                let host: UIViewController = self.mainShell ?? self
                if id == "drive" { host.presentDrive(app: self.app) }
                else { host.presentAutomations(app: self.app) }
            }
            if let mainShell { mainShell.setDrawerOpen(false, completion: show) }
            else { show() }
        case "new-space":
            handleHeaderAdd("spaces")
        case "open-archived":
            navigationController?.pushViewController(
                FolderViewController(app: app, folder: FolderRowVM(id: "archived", name: "Archived", count: app.archived.count, symbol: "archivebox")),
                animated: true
            )
        default:
            break
        }
    }

    override func buildSections() -> [SectionSpec] {
        let q = query.trimmingCharacters(in: .whitespaces)
        if !q.isEmpty {
            let hits = app.search(q)
            let spaceHits = hits.filter(\.isSpace)
            let threadHits = hits.filter { !$0.isSpace }
            var out: [SectionSpec] = []
            if !spaceHits.isEmpty {
                out.append(SectionSpec(
                    id: "search-spaces",
                    header: "Spaces",
                    sessions: spaceHits,
                    meta: SectionMeta(collapsible: false, showRule: true, showCount: true)
                ))
            }
            if !threadHits.isEmpty {
                out.append(SectionSpec(
                    id: "search-threads",
                    header: "Threads",
                    sessions: threadHits,
                    meta: SectionMeta(collapsible: false, showRule: true, showCount: true)
                ))
            }
            return out
        }

        var out = [SectionSpec(id: "workspace-links", header: nil, actions: [
            (id: "drive", title: "Drive", symbol: "externaldrive"),
            (id: "automations", title: "Automations", symbol: "bolt"),
        ])]
        if app.activityOn { return out + activitySections() }

        // 1. Spaces — always separated from Threads
        let spaces = app.frontPage.spaces
        out.append(SectionSpec(
            id: "spaces",
            header: "Spaces",
            sessions: spaces,
            actions: spaces.isEmpty ? [(id: "new-space", title: "New space", symbol: "plus")] : [],
            meta: SectionMeta(
                collapsible: false,
                showRule: true,
                showCount: false,
                addSymbol: "plus",
                addIdentifier: "new-space",
                addLabel: "New space"
            )
        ))

        // 2. Pinned & custom sections (Threads only — core excludes Spaces)
        for f in app.frontPage.folders {
            out.append(SectionSpec(
                id: f.id,
                header: f.name,
                sessions: app.sessions(inFolder: f.id),
                meta: SectionMeta(collapsible: true, showRule: true, showCount: true)
            ))
        }

        // 3. Threads (either grouped by project or clean recent list)
        if app.groupByProject {
            out.append(SectionSpec(
                id: "threads-divider",
                header: "Threads",
                meta: threadHeader()
            ))
            for g in app.frontPage.projectGroups {
                out.append(SectionSpec(
                    id: g.id,
                    header: g.name,
                    sessions: g.sessions,
                    meta: SectionMeta(collapsible: true, showRule: false, showCount: true, hideProjectOnRows: true)
                ))
            }
        } else {
            out.append(SectionSpec(
                id: "recent",
                header: "Threads",
                sessions: app.frontPage.sessions,
                meta: threadHeader()
            ))
        }

        // 4. Archived footer section
        if !app.archived.isEmpty {
            out.append(SectionSpec(
                id: "archived-link",
                header: "Archived",
                actions: [(id: "open-archived", title: app.archived.count == 1 ? "1 archived" : "\(app.archived.count) archived", symbol: "archivebox")],
                meta: SectionMeta(collapsible: false, showRule: true, showCount: false)
            ))
        }

        return out
    }

    private func threadHeader(collapsible: Bool = false) -> SectionMeta {
        SectionMeta(collapsible: collapsible, showCount: collapsible, addSymbol: "plus",
                    addIdentifier: "new-thread", addLabel: "New thread")
    }

    private func activitySections() -> [SectionSpec] {
        var out: [SectionSpec] = []
        let now = Date()

        let spaces = app.frontPage.spaces
        out.append(SectionSpec(
            id: "spaces",
            header: "Spaces",
            sessions: spaces,
            actions: spaces.isEmpty ? [(id: "new-space", title: "New space", symbol: "plus")] : [],
            meta: SectionMeta(
                collapsible: false,
                showRule: true,
                showCount: false,
                addSymbol: "plus",
                addIdentifier: "new-space",
                addLabel: "New space"
            )
        ))

        let pinned = app.sessions(inFolder: "pinned")
        if !pinned.isEmpty {
            out.append(SectionSpec(
                id: "pinned",
                header: "Pinned",
                sessions: pinned.map { ActivityList.decorate($0, now: now) },
                meta: SectionMeta(collapsible: true, showRule: true, showCount: true)
            ))
        }
        var rows = app.frontPage.sessions
        for f in app.frontPage.folders where f.id != "pinned" {
            rows += app.sessions(inFolder: f.id)
        }
        let page = ActivityList.page(rows, workingShelf: app.activityWorkingShelf, now: now)
        out.append(SectionSpec(
            id: ActivityList.Section.list,
            header: "Threads",
            sessions: page.list,
            meta: threadHeader(collapsible: true)
        ))
        if !page.working.isEmpty {
            out.append(SectionSpec(
                id: ActivityList.Section.working,
                header: "Working",
                sessions: page.working,
                meta: SectionMeta(collapsible: true, showRule: true, showCount: true)
            ))
        }
        if !page.asleep.isEmpty {
            out.append(SectionSpec(
                id: ActivityList.Section.asleep,
                header: "Asleep",
                sessions: page.asleep,
                meta: SectionMeta(collapsible: true, showRule: true, showCount: true)
            ))
        }
        if !app.archived.isEmpty {
            archivedTotal = app.archived.count
            out.append(SectionSpec(
                id: ActivityList.Section.archived,
                header: "Archived",
                sessions: Array(app.archived.prefix(archivedShown)),
                meta: SectionMeta(collapsible: true, showRule: true, showCount: true)
            ))
        }
        return out
    }

    private var archivedShown = 10
    private var archivedTotal = 0

    override func moreCount(_ id: String) -> Int {
        guard id == ActivityList.Section.archived, app.activityOn, !isCollapsed(id) else { return 0 }
        return max(0, archivedTotal - archivedShown)
    }

    override func showMore(_ id: String) {
        archivedShown += 25
        reload(animated: true)
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        if !inDrawer {
            wallpaper.frame = CGRect(x: 0, y: 0, width: view.bounds.width, height: min(view.bounds.height * 0.72, 760))
        }
    }

    override func listDidScroll(_ scrollView: UIScrollView) {
        guard !inDrawer else { return }
        let travel = scrollView.contentOffset.y + scrollView.adjustedContentInset.top
        wallpaper.scrollFade = 1 - max(0, travel) / max(1, wallpaper.bounds.height * 0.6)
    }

    override func dropTarget(_ id: String) -> SessionDropTarget? {
        guard query.trimmingCharacters(in: .whitespaces).isEmpty else { return nil }
        if id == "workspace-links" || id == "spaces" || id == "threads-divider" || id == "archived-link" { return nil }
        if app.activityOn { return id == "pinned" ? .pinned : nil }
        switch id {
        case "pinned": return .pinned
        case "recent": return .recent
        default: return app.frontPage.folders.contains { $0.id == id } ? .section(id) : nil
        }
    }

    override func headerMenu(_ id: String) -> UIMenu? {
        if id == "spaces" || id == "recent" || id == "threads-divider" || id == "archived-link" || id.hasPrefix(ActivityList.Section.list) { return nil }
        guard let folder = app.frontPage.folders.first(where: { $0.id == id }) else { return nil }
        let open = UIAction(title: "Open", image: UIImage(systemName: "arrow.up.right")) { [weak self] _ in self?.openFolder(id) }
        if id == "pinned" {
            return UIMenu(children: [
                open,
                UIAction(title: "Reorder…", image: UIImage(systemName: "arrow.up.arrow.down")) { [weak self] _ in self?.openFolder(id) },
            ])
        }
        return UIMenu(children: [
            open,
            UIAction(title: "Rename Section…", image: UIImage(systemName: "pencil")) { [weak self] _ in self?.renameSection(folder) },
            UIAction(title: "Delete Section", image: UIImage(systemName: "trash"), attributes: .destructive) { [weak self] _ in self?.app.deleteSection(id) },
        ])
    }

    func openActivitySettings() {
        let settings = ActivitySettingsViewController(app: app)
        if let nav = navigationController, splitViewController == nil || splitViewController?.isCollapsed == true {
            settings.hidesBottomBarWhenPushed = true
            nav.pushViewController(settings, animated: true)
        } else {
            let sheet = UINavigationController(rootViewController: settings)
            settings.navigationItem.rightBarButtonItem = UIBarButtonItem(systemItem: .done, primaryAction: UIAction { [weak sheet] _ in sheet?.dismiss(animated: true) })
            present(sheet, animated: true)
        }
    }

    private func renameSection(_ folder: FolderRowVM) {
        let alert = UIAlertController(title: "Rename Section", message: nil, preferredStyle: .alert)
        alert.addTextField { $0.text = folder.name }
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        alert.addAction(UIAlertAction(title: "Rename", style: .default) { [weak self] _ in
            guard let name = alert.textFields?.first?.text?.trimmingCharacters(in: .whitespaces), !name.isEmpty else { return }
            self?.app.renameSection(folder.id, name)
        })
        present(alert, animated: true)
    }

    func optionsMenu() -> UIMenu {
        UIMenu(children: [
            UIDeferredMenuElement.uncached { [weak self] done in
                guard let self else { return done([]) }
                done([
                    UIAction(title: "New Space…", image: SpaceIcon.image(side: 16)) { [weak self] _ in
                        self?.handleHeaderAdd("spaces")
                    },
                ])
            },
            UIDeferredMenuElement.uncached { [weak self] done in
                guard let self else { return done([]) }
                let app = self.app
                done([UIMenu(options: .displayInline, children: [
                    UIAction(title: "Activity", image: UIImage(systemName: "tray.full"), state: app.activityOn ? .on : .off) { _ in
                        app.activityOn.toggle()
                    },
                    UIAction(title: "Activity Settings…", image: UIImage(systemName: "gearshape")) { [weak self] _ in
                        self?.openActivitySettings()
                    },
                ])])
            },
            UIDeferredMenuElement.uncached { [weak self] done in
                guard let self else { return done([]) }
                let app = self.app
                let off: UIMenuElement.Attributes = app.activityOn ? .disabled : []
                done([
                    UIAction(title: "New Section…", image: UIImage(systemName: "folder.badge.plus"), attributes: off) { [weak self] _ in
                        self?.promptForSection { name in self?.app.createSection(name) }
                    },
                    UIAction(title: "Collapse All", image: UIImage(systemName: "rectangle.compress.vertical")) { [weak self] _ in
                        guard let self else { return }
                        if self.app.activityOn {
                            let ids = ["pinned", ActivityList.Section.list] + Array(ActivityList.Section.shelves)
                            for id in ids where !self.isCollapsed(id) { self.setCollapsed(id, true) }
                            UISelectionFeedbackGenerator().selectionChanged()
                            self.reload(animated: true)
                            return
                        }
                        var ids = self.app.frontPage.folders.map(\.id)
                        if self.app.groupByProject { ids += self.app.frontPage.projectGroups.map(\.id) }
                        for id in ids where !self.isCollapsed(id) { self.toggleSection(id) }
                    },
                    UIAction(title: "Group by Project", image: UIImage(systemName: "square.stack.3d.up"), attributes: off, state: app.groupByProject ? .on : .off) { _ in
                        app.groupByProject.toggle()
                    },
                ])
            },
            UIAction(title: "Archived", image: UIImage(systemName: "archivebox")) { [weak self] _ in
                guard let self else { return }
                self.navigationController?.pushViewController(FolderViewController(app: self.app, folder: FolderRowVM(id: "archived", name: "Archived", count: 0, symbol: "archivebox")), animated: true)
            },
        ])
    }
}

final class FolderViewController: SessionListController {
    private let folder: FolderRowVM

    init(app: AppModel, folder: FolderRowVM) {
        self.folder = folder
        super.init(app: app)
        hidesBottomBarWhenPushed = true
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        archivedRows = folder.id == "archived"
        super.viewDidLoad()
        title = folder.name
        navigationItem.largeTitleDisplayMode = .always
        if folder.id == "pinned" {
            navigationItem.rightBarButtonItem = editButtonItem
            reorderable = true
            reload(animated: false)
            dataSource.reorderingHandlers.canReorderItem = { _ in true }
            dataSource.reorderingHandlers.didReorder = { [weak self] tx in self?.pinsReordered(tx) }
        } else if folder.id != "archived" {
            navigationItem.rightBarButtonItem = UIBarButtonItem(image: UIImage(systemName: "ellipsis"), menu: UIMenu(children: [
                UIAction(title: "Rename Section…", image: UIImage(systemName: "pencil")) { [weak self] _ in self?.renameSection() },
                UIAction(title: "Delete Section", image: UIImage(systemName: "trash"), attributes: .destructive) { [weak self] _ in self?.deleteSection() },
            ]))
        }
    }

    override func setEditing(_ editing: Bool, animated: Bool) {
        super.setEditing(editing, animated: animated)
        collectionView.isEditing = editing
    }

    override func buildSections() -> [SectionSpec] {
        [SectionSpec(id: "sessions", header: nil, sessions: app.sessions(inFolder: folder.id))]
    }

    private func pinsReordered(_ tx: NSDiffableDataSourceTransaction<String, Item>) {
        let ids = tx.finalSnapshot.itemIdentifiers.compactMap { item -> String? in
            if case let .session(id) = item { return id }
            return nil
        }
        for change in tx.difference.insertions {
            guard case let .insert(offset, item, _) = change, case let .session(id) = item else { continue }
            let after = offset > 0 ? ids[offset - 1] : nil
            let before = offset + 1 < ids.count ? ids[offset + 1] : nil
            app.movePin(id, after: after, before: before)
        }
    }

    private func renameSection() {
        let alert = UIAlertController(title: "Rename Section", message: nil, preferredStyle: .alert)
        alert.addTextField { [folder] in $0.text = folder.name }
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        alert.addAction(UIAlertAction(title: "Rename", style: .default) { [weak self] _ in
            guard let self, let name = alert.textFields?.first?.text?.trimmingCharacters(in: .whitespaces), !name.isEmpty else { return }
            self.app.renameSection(self.folder.id, name)
            self.title = name
        })
        present(alert, animated: true)
    }

    private func deleteSection() {
        let alert = UIAlertController(title: "Delete “\(folder.name)”?", message: "Its threads move back to the main list.", preferredStyle: .actionSheet)
        alert.addAction(UIAlertAction(title: "Delete Section", style: .destructive) { [weak self] _ in
            guard let self else { return }
            self.app.deleteSection(self.folder.id)
            self.navigationController?.popViewController(animated: true)
        })
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        alert.popoverPresentationController?.barButtonItem = navigationItem.rightBarButtonItem
        present(alert, animated: true)
    }
}

extension SessionsViewController: UISearchResultsUpdating {
    func updateSearchResults(for searchController: UISearchController) {
        query = searchController.searchBar.text ?? ""
    }
}

final class SearchViewController: SessionListController, UISearchResultsUpdating {
    private var query = ""

    override func viewDidLoad() {
        super.viewDidLoad()
        title = "Search"
        navigationItem.largeTitleDisplayMode = .always
        let search = UISearchController(searchResultsController: nil)
        search.searchResultsUpdater = self
        search.obscuresBackgroundDuringPresentation = false
        search.searchBar.placeholder = "Threads, spaces, projects"
        navigationItem.searchController = search
        navigationItem.hidesSearchBarWhenScrolling = false
    }

    func updateSearchResults(for searchController: UISearchController) {
        query = searchController.searchBar.text ?? ""
        reload(animated: true)
    }

    override func buildSections() -> [SectionSpec] {
        let hits = app.search(query)
        let spaces = hits.filter(\.isSpace)
        let threads = hits.filter { !$0.isSpace }
        var out: [SectionSpec] = []
        if !spaces.isEmpty { out.append(SectionSpec(id: "spaces", header: "Spaces", sessions: spaces)) }
        if !threads.isEmpty { out.append(SectionSpec(id: "threads", header: "Threads", sessions: threads)) }
        return out
    }
}

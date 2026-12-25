import UIKit

struct SessionRowVM: Hashable {
    enum Status: Hashable {
        case idle
        case completed
        case working
        case awaiting
        case errored
        case woke
    }

    enum PR: Hashable {
        case open, draft, merged, closed
    }

    let id: String
    var title: String
    var projectName: String
    var hasProject: Bool
    var colorIndex: Int
    var harness: String?
    var branch: String?
    var pr: PR?
    var prNumber: UInt64?
    var status: Status
    var timeLabel: String
    var unseen: Bool
    var pinned: Bool
    var sendFailed: Bool
    var waiting = false
    var canStopWaiting = false
    var waitingOn: String?
    var waitingMore = 0
    var sleepUntil: Date?
    var wokeAt: Date?
    var lastActivity = Date(timeIntervalSince1970: 0)
    var isSpace = false
    var goal: String?
    var coordinatorId: String?
    var spaceThreadCount = 0
    var preview: String?
}

struct FolderRowVM: Hashable {
    let id: String
    var name: String
    var count: Int
    var symbol: String
}

final class SessionCell: UICollectionViewListCell {
    static var height: CGFloat { (56 * TypeScale.factor).rounded() }

    private let glyph = UIImageView()
    private let title = FadingLabel()
    private let meta = FadingLabel()
    private let time = UILabel()
    private let status = StatusGlyph()
    private let prBadge = PRBadgeView()
    private let more = UILabel()
    private var vm: SessionRowVM?
    private var hideProject = false
    var isCurrent = false { didSet { if isCurrent != oldValue { setNeedsUpdateConfiguration() } } }

    override init(frame: CGRect) {
        super.init(frame: frame)
        title.textColor = Palette.text
        time.textAlignment = .right
        glyph.contentMode = .scaleAspectFit
        glyph.tintColor = Palette.secondary
        more.textAlignment = .right
        for v in [glyph, title, meta, time, status, prBadge, more] as [UIView] { contentView.addSubview(v) }
        var bg = UIBackgroundConfiguration.listCell()
        bg.backgroundColor = .clear
        backgroundConfiguration = bg
        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (cell: SessionCell, _) in
            if let vm = cell.vm { cell.configure(vm, hideProject: cell.hideProject) }
        }
    }

    required init?(coder: NSCoder) { fatalError() }

    override func updateConfiguration(using state: UICellConfigurationState) {
        var bg = UIBackgroundConfiguration.listCell().updated(for: state)
        bg.backgroundColor = state.isHighlighted || state.isSelected ? Palette.controlFill : isCurrent ? Palette.rowActive : .clear
        bg.cornerRadius = 12
        bg.backgroundInsets = NSDirectionalEdgeInsets(top: 1, leading: 10, bottom: 1, trailing: 10)
        backgroundConfiguration = bg
    }

    override func preferredLayoutAttributesFitting(_ attrs: UICollectionViewLayoutAttributes) -> UICollectionViewLayoutAttributes {
        attrs.size.height = Self.height
        return attrs
    }

    static func corner(_ vm: SessionRowVM) -> (word: String, color: UIColor, glyph: StatusGlyph.Kind)? {
        if vm.sendFailed { return ("Failed", Palette.danger, .dot(Palette.danger)) }
        switch vm.status {
        case .working: return ("Working", StatusTone.working, .dot(StatusTone.working))
        case .awaiting: return ("Needs you", StatusTone.input, .dot(StatusTone.input))
        case .errored: return ("Failed", StatusTone.failed, .dot(StatusTone.failed))
        case .completed: return vm.unseen ? (vm.timeLabel, StatusTone.done, .dot(StatusTone.done)) : nil
        case .woke: return ("Woke", StatusTone.input, .symbol("alarm", StatusTone.input))
        case .idle: return nil
        }
    }

    func configure(_ vm: SessionRowVM, hideProject: Bool = false) {
        self.vm = vm
        self.hideProject = hideProject

        if vm.isSpace {
            glyph.image = SpaceIcon.image(side: Self.markSide)
            glyph.tintColor = vm.status == .awaiting || vm.status == .working ? Palette.accent : Palette.secondary
            glyph.alpha = 0.9
        } else {
            let img = BrandMarks.image(for: vm.harness ?? "claude-code", side: Self.markSide)
            glyph.image = img
            glyph.tintColor = Palette.secondary
            glyph.alpha = img?.renderingMode == .alwaysOriginal ? 0.85 : 0.72
        }

        title.text = vm.title
        title.font = Fonts.ui(vm.unseen ? .sansSemibold : .sansMedium, TypeScale.size(15.5))
        title.textColor = vm.unseen || vm.status == .awaiting ? Palette.text : Palette.text.withAlphaComponent(0.9)

        let metaFont = Fonts.ui(.sans, TypeScale.size(12.5))
        let metaText = NSMutableAttributedString()
        if vm.isSpace {
            var parts: [String] = []
            if vm.hasProject { parts.append(vm.projectName) }
            if vm.spaceThreadCount > 0 {
                parts.append(vm.spaceThreadCount == 1 ? "1 thread" : "\(vm.spaceThreadCount) threads")
            }
            if parts.isEmpty, let g = vm.goal, !g.isEmpty {
                parts.append(g)
            } else if parts.isEmpty, let p = vm.preview, !p.isEmpty {
                parts.append(p)
            }
            let sub = parts.isEmpty ? "Space" : parts.joined(separator: " · ")
            metaText.append(NSAttributedString(string: sub, attributes: [.font: metaFont, .foregroundColor: Palette.tertiary]))
        } else if let waitingOn = vm.waitingOn {
            metaText.append(NSAttributedString(string: "Waiting on " + waitingOn, attributes: [.font: metaFont, .foregroundColor: Palette.secondary]))
        } else if hideProject {
            let sub = (vm.preview?.isEmpty == false ? vm.preview : nil) ?? vm.branch ?? ""
            metaText.append(NSAttributedString(string: sub, attributes: [.font: metaFont, .foregroundColor: Palette.tertiary]))
        } else {
            if vm.hasProject {
                metaText.append(NSAttributedString(string: vm.projectName, attributes: [.font: metaFont, .foregroundColor: Palette.secondary]))
                if let p = vm.preview, !p.isEmpty {
                    metaText.append(NSAttributedString(string: " · " + p, attributes: [.font: metaFont, .foregroundColor: Palette.tertiary]))
                } else if let b = vm.branch, !b.isEmpty {
                    metaText.append(NSAttributedString(string: " · " + b, attributes: [.font: metaFont, .foregroundColor: Palette.tertiary]))
                }
            } else if let p = vm.preview, !p.isEmpty {
                metaText.append(NSAttributedString(string: p, attributes: [.font: metaFont, .foregroundColor: Palette.tertiary]))
            } else {
                metaText.append(NSAttributedString(string: vm.projectName, attributes: [.font: metaFont, .foregroundColor: Palette.tertiary]))
            }
        }
        meta.attributedText = metaText

        if !vm.isSpace, let pr = vm.pr, let n = vm.prNumber {
            prBadge.isHidden = false
            prBadge.configure(number: n, state: pr, size: TypeScale.size(10.5))
        } else {
            prBadge.isHidden = true
        }

        more.isHidden = vm.waitingOn == nil || vm.waitingMore == 0 || !prBadge.isHidden
        more.text = "+\(vm.waitingMore)"
        more.font = Fonts.ui(.sansMedium, TypeScale.size(11.5))
        more.textColor = Palette.tertiary

        let corner = Self.corner(vm)
        if let corner {
            time.text = corner.word
            time.textColor = corner.color
            time.font = Fonts.ui(.sansMedium, TypeScale.size(12))
            status.kind = corner.glyph
            status.isHidden = false
        } else {
            time.text = vm.timeLabel
            time.textColor = StatusTone.time
            time.font = Fonts.ui(.sans, TypeScale.size(12))
            status.kind = .none
            status.isHidden = true
        }

        let kindLabel = vm.isSpace ? "Space" : nil
        accessibilityLabel = [vm.title, kindLabel, vm.hasProject ? vm.projectName : nil, corner?.word, prBadge.isHidden ? nil : prBadge.accessibilityLabel]
            .compactMap { $0 }
            .joined(separator: ", ")
        accessibilityIdentifier = "session-\(vm.id)"
        setNeedsLayout()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let b = contentView.bounds
        let left: CGFloat = 20
        let right: CGFloat = 18
        let k = TypeScale.factor
        let titleY = (9 * k).rounded()
        let titleH = (20 * k).rounded()
        let metaY = (31 * k).rounded()
        let metaH = (17 * k).rounded()
        let mark = Self.markSide
        let titleFont = title.font ?? Fonts.ui(.sansMedium, TypeScale.size(15.5))
        let baseline = titleY + (titleH - titleFont.lineHeight) / 2 + titleFont.ascender
        glyph.frame = CGRect(x: left, y: (baseline - titleFont.xHeight / 2 - mark / 2).rounded(), width: mark, height: mark)
        let textX = left + mark + 12

        let tw = ceil(time.sizeThatFits(CGSize(width: 120, height: 32)).width)
        time.frame = CGRect(x: b.width - right - tw, y: titleY, width: tw, height: titleH)
        var trailing = time.frame.minX - 8
        if !status.isHidden {
            status.frame = CGRect(x: time.frame.minX - 4 - 10, y: titleY + titleH / 2 - 5, width: 10, height: 10)
            trailing = status.frame.minX - 8
        }
        title.frame = CGRect(x: textX, y: titleY, width: max(0, trailing - textX), height: titleH)

        var metaRight = b.width - right
        if !prBadge.isHidden {
            let size = prBadge.intrinsicContentSize
            prBadge.frame = CGRect(x: b.width - right - size.width, y: metaY + (metaH - size.height) / 2, width: size.width, height: size.height)
            metaRight = prBadge.frame.minX - 8
        } else if !more.isHidden {
            let w = ceil(more.sizeThatFits(CGSize(width: 60, height: metaH)).width)
            more.frame = CGRect(x: b.width - right - w, y: metaY, width: w, height: metaH)
            metaRight = more.frame.minX - 8
        }
        meta.frame = CGRect(x: textX, y: metaY, width: max(0, metaRight - textX), height: metaH)
    }

    static let markSide: CGFloat = 16
}

final class FolderCell: UICollectionViewListCell {
    static var height: CGFloat { (44 * TypeScale.factor).rounded() }

    override func preferredLayoutAttributesFitting(_ attrs: UICollectionViewLayoutAttributes) -> UICollectionViewLayoutAttributes {
        attrs.size.height = Self.height
        return attrs
    }

    func configure(_ vm: FolderRowVM) {
        var c = UIListContentConfiguration.cell()
        c.image = UIImage(systemName: vm.symbol, withConfiguration: UIImage.SymbolConfiguration(pointSize: 15, weight: .regular))
        c.imageProperties.tintColor = Palette.secondary
        c.imageToTextPadding = 12
        let text = NSMutableAttributedString(string: vm.name, attributes: [.font: Fonts.ui(.sansMedium, TypeScale.size(15)), .foregroundColor: Palette.secondary])
        if vm.count > 0 {
            text.append(NSAttributedString(string: "  \(vm.count)", attributes: [.font: Fonts.ui(.sans, TypeScale.size(14)), .foregroundColor: Palette.tertiary]))
        }
        c.attributedText = text
        c.directionalLayoutMargins = NSDirectionalEdgeInsets(top: 0, leading: 20, bottom: 0, trailing: 18)
        contentConfiguration = c
        var bg = UIBackgroundConfiguration.listCell()
        bg.backgroundColor = .clear
        backgroundConfiguration = bg
        accessories = [.disclosureIndicator(options: .init(tintColor: Palette.tertiary))]
        accessibilityIdentifier = "folder-\(vm.id)"
    }

    override func updateConfiguration(using state: UICellConfigurationState) {
        var bg = UIBackgroundConfiguration.listCell().updated(for: state)
        bg.backgroundColor = state.isHighlighted || state.isSelected ? Palette.controlFill : .clear
        bg.cornerRadius = 12
        bg.backgroundInsets = NSDirectionalEdgeInsets(top: 1, leading: 10, bottom: 1, trailing: 10)
        backgroundConfiguration = bg
    }
}

final class SectionHeaderCell: UICollectionViewListCell {
    struct State: Equatable {
        let id: String
        var title: String
        var count: Int
        var collapsed: Bool
        var collapsible: Bool = true
        var showRule: Bool = true
        var showCount: Bool = false
        var addSymbol: String? = nil
        var addIdentifier: String? = nil
        var addLabel: String? = nil
    }

    static var height: CGFloat { (38 * TypeScale.factor).rounded() }
    private let title = FadingLabel()
    private let count = UILabel()
    private let rule = UIView()
    private let chevron = UIImageView(image: UIImage(systemName: "chevron.down", withConfiguration: UIImage.SymbolConfiguration(pointSize: 10, weight: .medium)))
    private let addButton = UIButton(type: .system)
    private var shownCollapsed: Bool?
    private var state: State?
    var onAdd: (() -> Void)?

    override init(frame: CGRect) {
        super.init(frame: frame)
        title.textColor = Palette.secondary
        count.textColor = Palette.tertiary
        rule.backgroundColor = Palette.dual(UIColor(white: 0, alpha: 0.08), UIColor(white: 1, alpha: 0.08))
        rule.isUserInteractionEnabled = false
        chevron.tintColor = Palette.tertiary
        chevron.contentMode = .center
        addButton.tintColor = Palette.secondary
        addButton.addAction(UIAction { [weak self] _ in self?.onAdd?() }, for: .touchUpInside)
        for v in [title, count, rule, chevron, addButton] as [UIView] { contentView.addSubview(v) }
        accessibilityTraits = .button
    }

    required init?(coder: NSCoder) { fatalError() }

    override func preferredLayoutAttributesFitting(_ attrs: UICollectionViewLayoutAttributes) -> UICollectionViewLayoutAttributes {
        attrs.size.height = Self.height
        return attrs
    }

    override func updateConfiguration(using state: UICellConfigurationState) {
        var bg = UIBackgroundConfiguration.listCell().updated(for: state)
        bg.backgroundColor = (self.state?.collapsible == true && state.isHighlighted) ? Palette.controlFill : .clear
        bg.cornerRadius = 10
        bg.backgroundInsets = NSDirectionalEdgeInsets(top: 4, leading: 10, bottom: 2, trailing: 10)
        backgroundConfiguration = bg
    }

    func configure(_ s: State) {
        self.state = s
        title.font = Fonts.ui(.sansMedium, TypeScale.size(13))
        count.font = Fonts.ui(.sans, TypeScale.size(12.5))
        title.text = s.title
        count.text = s.showCount && s.count > 0 ? "\(s.count)" : ""
        count.isHidden = !(s.showCount && s.count > 0)
        rule.isHidden = !s.showRule
        chevron.isHidden = !s.collapsible

        if let sym = s.addSymbol {
            addButton.isHidden = false
            addButton.setImage(UIImage(systemName: sym, withConfiguration: UIImage.SymbolConfiguration(pointSize: 13, weight: .medium)), for: .normal)
            addButton.accessibilityIdentifier = s.addIdentifier
            addButton.accessibilityLabel = s.addLabel
        } else {
            addButton.isHidden = true
        }

        let rotate = { self.chevron.transform = s.collapsed ? CGAffineTransform(rotationAngle: -.pi / 2) : .identity }
        if shownCollapsed != nil, shownCollapsed != s.collapsed, window != nil {
            UIView.animate(withDuration: 0.28, delay: 0, usingSpringWithDamping: 0.88, initialSpringVelocity: 0, animations: rotate)
        } else {
            rotate()
        }
        shownCollapsed = s.collapsed
        accessibilityIdentifier = "section-\(s.id)"
        accessibilityLabel = s.count > 0 ? "\(s.title), \(s.count)" : s.title
        accessibilityValue = s.collapsible ? (s.collapsed ? "Collapsed" : "Expanded") : nil
        accessibilityTraits = s.collapsible ? .button : .header
        setNeedsLayout()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let b = contentView.bounds
        let h: CGFloat = 18
        let y = b.height - h - 5
        let left: CGFloat = 20
        let right: CGFloat = 18
        let tw = ceil(title.sizeThatFits(b.size).width)
        title.frame = CGRect(x: left, y: y, width: min(tw, b.width - 120), height: h)

        var ruleStart = title.frame.maxX + 10
        if !count.isHidden {
            let cw = ceil(count.sizeThatFits(b.size).width)
            count.frame = CGRect(x: title.frame.maxX + 6, y: y, width: cw, height: h)
            ruleStart = count.frame.maxX + 10
        }

        var ruleEnd = b.width - right
        if !chevron.isHidden {
            chevron.frame = CGRect(x: b.width - right - 14, y: y, width: 14, height: h)
            ruleEnd = chevron.frame.minX - 10
        }
        if !addButton.isHidden {
            let btnSide: CGFloat = 28
            let bx = (chevron.isHidden ? b.width - right : chevron.frame.minX - 4) - btnSide
            addButton.frame = CGRect(x: bx, y: y + (h - btnSide) / 2, width: btnSide, height: btnSide)
            ruleEnd = addButton.frame.minX - 8
        }

        let px = 1 / max(1, traitCollection.displayScale)
        let ruleW = max(0, ruleEnd - ruleStart)
        rule.frame = CGRect(x: ruleStart, y: (y + h / 2).rounded(), width: ruleW, height: px)
    }
}

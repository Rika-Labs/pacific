import XCTest

final class SessionFlowTests: XCTestCase {
    override func setUp() {
        continueAfterFailure = false
    }

    private func launch(_ args: [String] = [], fast: Bool = true) -> XCUIApplication {
        let app = XCUIApplication()
        app.launchArguments = ["-demo"] + (fast ? ["-fast"] : []) + args
        app.launch()
        return app
    }

    private func snapshot(_ app: XCUIApplication, _ name: String) {
        let shot = XCTAttachment(screenshot: app.screenshot())
        shot.name = name
        shot.lifetime = .keepAlways
        add(shot)
    }

    private func openDrawer(_ app: XCUIApplication) {
        let toggle = app.buttons["sidebar-toggle"]
        XCTAssertTrue(toggle.waitForExistence(timeout: 10))
        toggle.tap()
        XCTAssertTrue(app.staticTexts["Threads"].waitForExistence(timeout: 5))
    }

    func testColdLaunchOpensNewThreadAndDrawerSeparatesSpacesAndThreads() {
        let app = launch()
        XCTAssertTrue(app.staticTexts["What are we building?"].waitForExistence(timeout: 10), "opens directly to a calm New Thread")
        XCTAssertTrue(app.textViews["composer-input"].exists)
        XCTAssertTrue(app.keyboards.firstMatch.waitForNonExistence(timeout: 2), "keyboard stays down on calm cold launch")
        snapshot(app, "cold-launch-new-thread")

        openDrawer(app)
        XCTAssertTrue(app.cells["section-spaces"].waitForExistence(timeout: 5), "Spaces section exists")
        XCTAssertTrue(app.cells["session-space-lead-pacific"].waitForExistence(timeout: 5), "Space shown under Spaces")
        XCTAssertTrue(app.buttons["new-space"].exists, "Spaces has + button to create a Space")
        snapshot(app, "drawer-spaces-and-threads")

        let pinned = app.cells["section-pinned"]
        XCTAssertTrue(pinned.exists)
        let wasCollapsed = pinned.value as? String == "Collapsed"
        pinned.tap()
        XCTAssertEqual(pinned.value as? String, wasCollapsed ? "Expanded" : "Collapsed")
        pinned.tap()
        XCTAssertEqual(pinned.value as? String, wasCollapsed ? "Collapsed" : "Expanded")
        pinned.press(forDuration: 0.8)
        app.buttons["Open"].tap()
        XCTAssertTrue(app.navigationBars["Pinned"].waitForExistence(timeout: 5))
        snapshot(app, "pinned-folder")
    }

    func testDelegatedThreadCanReturnToSpaceAndReopenChild() {
        let app = launch(["-route", "thread:thread-space-drawer"])
        let back = app.buttons["back-to-space"]
        XCTAssertTrue(back.waitForExistence(timeout: 10))
        back.tap()
        let threads = app.buttons["space-threads"]
        XCTAssertTrue(threads.waitForExistence(timeout: 5))
        threads.tap()
        let child = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Polish mobile drawer transitions'")).firstMatch
        XCTAssertTrue(child.waitForExistence(timeout: 5))
        child.tap()
        XCTAssertTrue(back.waitForExistence(timeout: 5))
    }

    func testDrawerWorkspaceDestinationsAndDriveAttachment() {
        let app = launch()
        openDrawer(app)
        let drive = app.cells["action-drive"]
        XCTAssertTrue(drive.waitForExistence(timeout: 5))
        XCTAssertTrue(app.cells["action-automations"].exists)
        drive.tap()
        let close = app.buttons["drive-close"]
        XCTAssertTrue(close.waitForExistence(timeout: 5))
        close.tap()
        let attach = app.buttons["composer-attach"]
        XCTAssertTrue(attach.waitForExistence(timeout: 5))
        attach.tap()
        XCTAssertTrue(app.buttons["Drive"].waitForExistence(timeout: 5))
        app.buttons["Drive"].tap()
        XCTAssertTrue(close.waitForExistence(timeout: 5))
    }

    func testNewAutomationStartsWithManualAndNewThread() {
        let app = launch(["-route", "threads"])
        let automations = app.cells["action-automations"]
        XCTAssertTrue(automations.waitForExistence(timeout: 10))
        automations.tap()
        let add = app.buttons["automation-add"]
        XCTAssertTrue(add.waitForExistence(timeout: 5))
        add.tap()
        XCTAssertTrue(app.textFields["automation-name"].waitForExistence(timeout: 5))
        XCTAssertFalse(app.buttons["automation-save"].isEnabled)
        let mode = app.descendants(matching: .any)["automation-mode"]
        XCTAssertTrue(mode.exists)
        XCTAssertTrue(mode.label.contains("New thread") || (mode.value as? String) == "New thread")
        app.swipeUp(velocity: .slow)
        XCTAssertEqual(app.switches["automation-manual"].firstMatch.value as? String, "1")
    }

    func testCreateSpaceFromDrawer() {
        let app = launch(["-route", "threads"])
        let addSpace = app.buttons["new-space"]
        XCTAssertTrue(addSpace.waitForExistence(timeout: 10))
        addSpace.tap()
        let name = app.textFields["space-name-field"]
        XCTAssertTrue(name.waitForExistence(timeout: 5))
        name.typeText("Release Prep")
        app.buttons["space-create-confirm"].tap()
        XCTAssertTrue(app.scrollViews["transcript"].waitForExistence(timeout: 10), "opens newly created Space")
        XCTAssertTrue(
            app.staticTexts.matching(NSPredicate(format: "label CONTAINS 'Ready in' AND label CONTAINS 'Release Prep'")).firstMatch.waitForExistence(timeout: 10),
            "new Space greets first"
        )
        snapshot(app, "created-space")
    }

    func testSendEchoesAndStreamsReply() {
        let app = launch(["-route", "thread:thread-deploy"])
        let input = app.textViews["composer-input"]
        XCTAssertTrue(input.waitForExistence(timeout: 10))
        input.tap()
        input.typeText("Summarize the launch post in three bullets.")
        app.buttons["composer-send"].tap()
        XCTAssertTrue(app.keyboards.firstMatch.waitForNonExistence(timeout: 3), "keyboard dismissed on send")
        let echo = app.descendants(matching: .any).matching(NSPredicate(format: "label BEGINSWITH 'You: Summarize the launch post'")).firstMatch
        XCTAssertTrue(echo.waitForExistence(timeout: 3))
        snapshot(app, "streaming")
        let reply = app.staticTexts.matching(identifier: "row-markdown").element(boundBy: 0)
        XCTAssertTrue(reply.waitForExistence(timeout: 15))
        XCTAssertTrue(app.buttons["Send message"].waitForExistence(timeout: 30))
        snapshot(app, "reply-complete")
    }

    func testLongDraftRestsAsWholeLinePreview() {
        let app = launch(["-route", "thread:thread-deploy"])
        let input = app.textViews["composer-input"]
        XCTAssertTrue(input.waitForExistence(timeout: 10))
        input.tap()
        input.typeText("let's fix the new worktree icon it makes no sense, also let's make it so that there's no descriptions the line is too long and wraps onto a fourth line")
        snapshot(app, "draft-focused")
        openDrawer(app)
        let row = app.cells["session-thread-deploy"]
        XCTAssertTrue(row.waitForExistence(timeout: 5))
        row.tap()
        XCTAssertTrue(input.waitForExistence(timeout: 10))
        XCTAssertTrue(app.keyboards.firstMatch.waitForNonExistence(timeout: 3))
        snapshot(app, "draft-resting")
        XCTAssertLessThan(input.frame.height, 90)
        input.tap()
        XCTAssertGreaterThan(input.frame.height, 90, "focusing restores the full draft")
        snapshot(app, "draft-reopened")
    }

    func testQuestionPanelAnswersAndResumes() {
        let app = launch(["-route", "thread:thread-deploy"])
        let input = app.textViews["composer-input"]
        XCTAssertTrue(input.waitForExistence(timeout: 10))
        input.tap()
        input.typeText("Pick a tone for the post ?ask")
        app.buttons["composer-send"].tap()
        let option = app.buttons["question-option-0"]
        XCTAssertTrue(option.waitForExistence(timeout: 20))
        snapshot(app, "question")
        option.tap()
        XCTAssertTrue(input.waitForExistence(timeout: 10), "composer returns after answering")
    }

    func testQueueWhileWorking() {
        let app = launch(["-route", "thread:thread-home", "-longreply"], fast: false)
        let input = app.textViews["composer-input"]
        XCTAssertTrue(input.waitForExistence(timeout: 10))
        input.tap()
        input.typeText("Write a long reply please.")
        app.buttons["composer-send"].tap()
        XCTAssertTrue(app.buttons["Stop response"].waitForExistence(timeout: 5))
        input.tap()
        input.typeText("Then add a TL;DR.")
        XCTAssertTrue(app.buttons["Queue message"].waitForExistence(timeout: 2))
        app.buttons["Queue message"].tap()
        XCTAssertTrue(app.buttons["More queue actions"].waitForExistence(timeout: 5))
        snapshot(app, "queued")
        input.tap()
        input.typeText("And link the docs, with a much longer follow-up line that has to wrap or fade somewhere.")
        app.buttons["Queue message"].tap()
        let second = app.buttons.matching(NSPredicate(format: "label == 'More queue actions'")).element(boundBy: 1)
        XCTAssertTrue(second.waitForExistence(timeout: 5))
        XCTAssertTrue(second.isHittable, "the long row's actions stay on the card")
        XCTAssertLessThanOrEqual(second.frame.maxX, app.windows.firstMatch.frame.maxX)
        snapshot(app, "queued-two")
        app.scrollViews["transcript"].coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.3)).tap()
        sleep(1)
        snapshot(app, "queued-resting")
    }

    func testJumpToLatestAfterScrollingUp() {
        let app = launch(["-route", "thread:thread-veil", "-big"])
        let transcript = app.scrollViews["transcript"]
        XCTAssertTrue(transcript.waitForExistence(timeout: 10))
        transcript.swipeDown(velocity: .fast)
        transcript.swipeDown(velocity: .fast)
        let jump = app.buttons["jump-to-latest"]
        XCTAssertTrue(jump.waitForExistence(timeout: 5))
        snapshot(app, "scrolled-up")
        jump.tap()
    }

    func testBottomBarSearch() {
        let app = launch(["-route", "threads"])
        XCTAssertTrue(app.staticTexts["Threads"].waitForExistence(timeout: 10))
        let compose = app.buttons["new-session"]
        XCTAssertTrue(compose.waitForExistence(timeout: 5))
        let searchBtn = app.buttons["drawer-search-button"]
        XCTAssertTrue(searchBtn.waitForExistence(timeout: 5), "search in the drawer bar")
        searchBtn.tap()
        let field = app.textFields["drawer-search"]
        XCTAssertTrue(field.waitForExistence(timeout: 5), "drawer search field appears")
        field.typeText("wrangler")
        let match = app.staticTexts.matching(NSPredicate(format: "label CONTAINS 'Wrangler deploy hygiene'")).firstMatch
        XCTAssertTrue(match.waitForExistence(timeout: 5), "match shown")
        XCTAssertFalse(app.staticTexts.matching(NSPredicate(format: "label CONTAINS 'Agent visuals'")).firstMatch.exists, "non-matches filtered out")
        snapshot(app, "bottom-bar-search")
        app.buttons["close"].firstMatch.tap()
        XCTAssertTrue(compose.waitForExistence(timeout: 5), "bar back after search")
        XCTAssertTrue(compose.isHittable, "New thread usable after search")
    }

    func testTappingLinkOpensIt() {
        let app = launch(["-route", "thread:thread-cjk"])
        XCTAssertTrue(app.scrollViews["transcript"].waitForExistence(timeout: 10))
        let link = app.descendants(matching: .any).matching(NSPredicate(format: "identifier == 'transcript-link' AND value CONTAINS 'wikipedia'")).firstMatch
        XCTAssertTrue(link.waitForExistence(timeout: 10), "link exposed")
        for _ in 0..<4 where !link.isHittable { app.scrollViews["transcript"].swipeUp() }
        link.tap()
        XCTAssertTrue(app.buttons["Done"].waitForExistence(timeout: 8) || app.buttons["Close"].waitForExistence(timeout: 1), "link opened")
        snapshot(app, "link-opened")
    }

    func testNotificationTapOpensSession() throws {
        try XCTSkipUnless(FileManager.default.fileExists(atPath: "/tmp/pacific-push-host"), "no host push sender")
        let ready = "/tmp/pacific-push-ready"
        try? FileManager.default.removeItem(atPath: ready)
        let app = launch(["-route", "threads"])
        XCTAssertTrue(app.buttons["bottom-settings"].waitForExistence(timeout: 10))
        app.buttons["bottom-settings"].tap()
        let toggle = app.switches["toggle-notify:enabled"]
        XCTAssertTrue(toggle.waitForExistence(timeout: 5))
        if (toggle.value as? String) != "1" {
            toggle.tap()
            let springboard = XCUIApplication(bundleIdentifier: "com.apple.springboard")
            let allow = springboard.buttons["Allow"]
            if allow.waitForExistence(timeout: 5) { allow.tap() }
        }
        XCTAssertTrue(app.switches["toggle-notify:done"].waitForExistence(timeout: 5), "kinds shown once on")
        snapshot(app, "notification-settings")
        XCUIDevice.shared.press(.home)
        FileManager.default.createFile(atPath: ready, contents: Data())
        let springboard = XCUIApplication(bundleIdentifier: "com.apple.springboard")
        let banner = springboard.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS 'Run finished'")).firstMatch
        guard banner.waitForExistence(timeout: 45) else {
            throw XCTSkip("no notification delivered (host didn't push)")
        }
        banner.tap()
        XCTAssertTrue(app.staticTexts.matching(NSPredicate(format: "label CONTAINS 'Wrangler deploy hygiene'")).firstMatch.waitForExistence(timeout: 10), "tapped session opened")
        snapshot(app, "notification-opened")
    }

    func testUnknownThreadRouteReturnsToNewThread() {
        let threadId = "missing-notification-thread-\(UUID().uuidString)"
        let app = launch(["-route", "thread:\(threadId)"])
        XCTAssertTrue(app.staticTexts["Couldn't open thread. Try again."].waitForExistence(timeout: 10))
        XCTAssertTrue(app.buttons["sidebar-toggle"].waitForExistence(timeout: 5))
        XCTAssertTrue(app.staticTexts["What are we building?"].waitForExistence(timeout: 5))
        XCTAssertFalse(app.scrollViews["transcript"].exists, "failed open must not present a conversation")
        XCTAssertFalse(app.staticTexts["Unavailable"].exists)

        let prompt = app.staticTexts.matching(NSPredicate(
            format: "label == %@",
            "You: How does the layout engine avoid measuring text on the main thread?"
        )).firstMatch
        let reply = app.staticTexts.matching(NSPredicate(
            format: "label CONTAINS %@", "Plan for the rewrite"
        )).firstMatch
        XCTAssertFalse(prompt.exists, "fixture prompt must never appear for a missing thread")
        XCTAssertFalse(reply.exists, "fixture reply must never appear for a missing thread")
        XCTAssertFalse(app.cells["session-\(threadId)"].exists)
        snapshot(app, "unknown-thread-returned-to-new-thread")
    }

    func testSettingsFromDrawer() {
        let app = launch(["-route", "threads"])
        XCTAssertTrue(app.staticTexts["Threads"].waitForExistence(timeout: 10))
        snapshot(app, "drawer")
        app.buttons["bottom-settings"].tap()
        XCTAssertTrue(app.navigationBars["Settings"].waitForExistence(timeout: 5))
        snapshot(app, "settings")
        app.navigationBars["Settings"].buttons.firstMatch.tap()
        XCTAssertTrue(app.buttons["sidebar-toggle"].waitForExistence(timeout: 5))
        XCTAssertFalse(app.tabBars.firstMatch.exists, "no tab bar after Settings")
        openDrawer(app)
        app.cells["session-thread-cjk"].firstMatch.tap()
        XCTAssertTrue(app.scrollViews["transcript"].waitForExistence(timeout: 10))
        openDrawer(app)
        XCTAssertTrue(app.buttons["new-session"].waitForExistence(timeout: 5))
        XCTAssertFalse(app.tabBars.firstMatch.exists, "no tab bar after a thread")
        snapshot(app, "drawer-after-thread")
    }

    func testMathSettings() {
        let app = launch(["-route", "threads"])
        XCTAssertTrue(app.staticTexts["Threads"].waitForExistence(timeout: 10))
        app.buttons["bottom-settings"].tap()
        XCTAssertTrue(app.navigationBars["Settings"].waitForExistence(timeout: 5))
        let toggle = app.switches["toggle-math:render"]
        for _ in 0..<6 where !toggle.exists || !toggle.isHittable { app.swipeUp() }
        XCTAssertTrue(toggle.waitForExistence(timeout: 5))
        if (toggle.value as? String) != "1" { toggle.tap() }
        let font = app.cells["settings-math:font"]
        XCTAssertTrue(font.waitForExistence(timeout: 5), "font row shown while rendering")
        font.tap()
        for label in ["Fira Math", "STIX Two", "Computer Modern", "Libertinus", "Palatino", "Euler"] {
            XCTAssertTrue(app.buttons[label].waitForExistence(timeout: 5), label)
        }
        app.buttons["Computer Modern"].tap()
        XCTAssertTrue(app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS 'The classic LaTeX look.'")).firstMatch.waitForExistence(timeout: 5))
        font.tap()
        XCTAssertTrue(app.buttons["Fira Math"].waitForExistence(timeout: 5))
        app.buttons["Fira Math"].tap()
        let size = app.cells["settings-math:size"]
        XCTAssertTrue(size.waitForExistence(timeout: 5), "size row shown while rendering")
        for _ in 0..<3 where !size.isHittable { app.swipeUp() }
        size.tap()
        XCTAssertTrue(app.buttons["150%"].waitForExistence(timeout: 5))
        app.buttons["135%"].tap()
        XCTAssertTrue(app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS '135% of the text around it'")).firstMatch.waitForExistence(timeout: 5))
        size.tap()
        XCTAssertTrue(app.buttons["100%"].waitForExistence(timeout: 5))
        app.buttons["100%"].tap()
        XCTAssertTrue(app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS '100% of the text around it'")).firstMatch.waitForExistence(timeout: 5))
        toggle.tap()
        XCTAssertFalse(font.waitForExistence(timeout: 1), "font row hidden while off")
        XCTAssertFalse(size.exists, "size row hidden while off")
        snapshot(app, "math-settings-off")
        toggle.tap()
        XCTAssertTrue(font.waitForExistence(timeout: 5))
        XCTAssertTrue(size.waitForExistence(timeout: 5))
    }

    func testNewSessionFromAccessory() {
        let app = launch(["-route", "threads"])
        let accessory = app.buttons["new-session"]
        XCTAssertTrue(accessory.waitForExistence(timeout: 10))
        accessory.tap()
        let input = app.textViews["composer-input"]
        XCTAssertTrue(input.waitForExistence(timeout: 5))
        snapshot(app, "new-session")
        input.typeText("Add a dark mode toggle to settings")
        app.buttons["composer-send"].tap()
        XCTAssertTrue(app.scrollViews["transcript"].waitForExistence(timeout: 10), "hands off into the new thread")
        XCTAssertTrue(app.keyboards.firstMatch.waitForNonExistence(timeout: 3), "keyboard dismissed on send")
        XCTAssertTrue(app.descendants(matching: .any).matching(NSPredicate(format: "label BEGINSWITH 'You: Add a dark mode toggle'")).firstMatch.waitForExistence(timeout: 5))
        snapshot(app, "new-session-created")
    }

    func testFileMentionSuggestions() {
        let app = launch(["-route", "thread:thread-deploy"])
        let input = app.textViews["composer-input"]
        XCTAssertTrue(input.waitForExistence(timeout: 10))
        input.tap()
        input.typeText("Look at @lay")
        let first = app.buttons["mention-0"]
        XCTAssertTrue(first.waitForExistence(timeout: 5))
        snapshot(app, "mentions")
        first.tap()
        XCTAssertTrue((input.value as? String ?? "").contains("@mod.rs"), "token inserted: \(input.value ?? "")")
    }

    func testArchiveWithUndo() {
        let app = launch(["-route", "threads"])
        let cell = app.cells["session-thread-deploy"]
        XCTAssertTrue(cell.waitForExistence(timeout: 10))
        app.collectionViews.firstMatch.swipeUp()
        cell.swipeLeft()
        app.buttons["Archive"].tap()
        let undo = app.buttons["toast-action"]
        XCTAssertTrue(undo.waitForExistence(timeout: 3))
        snapshot(app, "archive-undo")
        undo.tap()
        XCTAssertTrue(app.cells["session-thread-deploy"].waitForExistence(timeout: 5), "unarchived thread returns")
    }

    func testSessionMenuHeaderAndDelete() {
        let app = launch(["-route", "threads"])
        let cell = app.cells["session-thread-cjk"]
        XCTAssertTrue(cell.waitForExistence(timeout: 10))
        cell.press(forDuration: 1.0)
        XCTAssertTrue(app.buttons["Delete"].waitForExistence(timeout: 5), "Delete in the list's menu")
        snapshot(app, "list-menu-delete")
        app.buttons["Delete"].tap()
        XCTAssertTrue(app.alerts["Delete thread?"].waitForExistence(timeout: 5))
        snapshot(app, "delete-confirm")
        app.alerts.buttons["Cancel"].tap()
        XCTAssertTrue(cell.waitForExistence(timeout: 5), "cancel keeps the thread")

        cell.tap()
        XCTAssertTrue(app.scrollViews["transcript"].waitForExistence(timeout: 10))
        let menu = app.buttons.matching(NSPredicate(format: "identifier IN {'session-menu', 'BottomOverflowBarButtonItem'}")).firstMatch
        XCTAssertTrue(menu.waitForExistence(timeout: 5))
        snapshot(app, "session-bar")
        menu.tap()
        let header = app.staticTexts.matching(NSPredicate(format: "label CONTAINS '多言語'")).firstMatch
        XCTAssertTrue(header.waitForExistence(timeout: 5), "title heads the menu")
        snapshot(app, "session-menu")
        app.buttons["Delete"].tap()
        XCTAssertTrue(app.alerts["Delete thread?"].waitForExistence(timeout: 5))
        app.alerts.buttons["Delete"].tap()
        XCTAssertTrue(app.staticTexts["What are we building?"].waitForExistence(timeout: 5), "back on New Thread")
        openDrawer(app)
        XCTAssertFalse(app.cells["session-thread-cjk"].waitForExistence(timeout: 2), "deleted")
    }

    func testNewProjectFolderBrowser() {
        let app = launch(["-route", "new"])
        let chip = app.buttons["composer-chip-project"]
        XCTAssertTrue(chip.waitForExistence(timeout: 10))
        chip.tap()
        let add = app.buttons["New Project…"]
        XCTAssertTrue(add.waitForExistence(timeout: 5))
        add.tap()
        let use = app.buttons["use-folder"]
        XCTAssertTrue(use.waitForExistence(timeout: 5))
        let firstFolder = app.collectionViews.cells.element(boundBy: 0)
        XCTAssertTrue(firstFolder.waitForExistence(timeout: 5))
        snapshot(app, "new-project")
        firstFolder.tap()
        XCTAssertTrue(use.waitForExistence(timeout: 5))
        use.tap()
        XCTAssertTrue(chip.waitForExistence(timeout: 10), "sheet dismissed after creating")
        XCTAssertFalse(use.exists)
    }

    func testProjectPickerGroupsClonesAndHostPicksCheckout() {
        let app = launch(["-route", "new"])
        let project = app.buttons["composer-chip-project"]
        XCTAssertTrue(project.waitForExistence(timeout: 10))
        project.tap()
        let pacific = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'pacific'"))
        XCTAssertTrue(pacific.firstMatch.waitForExistence(timeout: 5))
        XCTAssertEqual(pacific.count, 1, "one entry for both clones")
        snapshot(app, "project-menu")
        pacific.firstMatch.tap()
        let host = app.buttons["composer-chip-host"]
        XCTAssertTrue(host.waitForExistence(timeout: 5))
        host.tap()
        func item(_ name: String) -> XCUIElement {
            app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", name)).firstMatch
        }
        XCTAssertTrue(item("hetzner-01").waitForExistence(timeout: 5))
        XCTAssertTrue(item("MacBook Pro").exists)
        XCTAssertFalse(item("Mac Studio").exists, "only hosts with a checkout")
        snapshot(app, "host-menu")
        item("hetzner-01").tap()
        let moved = NSPredicate(format: "label CONTAINS 'hetzner-01'")
        expectation(for: moved, evaluatedWith: host)
        waitForExpectations(timeout: 5)
        XCTAssertTrue(project.label.contains("pacific"), "the project stays picked")
        snapshot(app, "picked-clone")
    }

    func testToolGroupExpandsAndShowsDetail() {
        let app = launch(["-route", "thread:thread-veil"])
        let expand = app.buttons["Expand"].firstMatch
        XCTAssertTrue(expand.waitForExistence(timeout: 10))
        expand.tap()
        let detail = app.buttons["Show details"].firstMatch
        XCTAssertTrue(detail.waitForExistence(timeout: 5))
        snapshot(app, "tools-expanded")
        detail.tap()
        XCTAssertTrue(app.buttons["Hide details"].firstMatch.waitForExistence(timeout: 5))
        sleep(1)
        snapshot(app, "tool-detail")
    }

    func testEffortPickerInSession() {
        let app = launch(["-route", "thread:thread-deploy"])
        let input = app.textViews["composer-input"]
        XCTAssertTrue(input.waitForExistence(timeout: 10))
        input.tap()
        let chip = app.buttons["composer-chip-effort"]
        XCTAssertTrue(chip.waitForExistence(timeout: 5))
        chip.tap()
        let item = app.collectionViews.buttons.element(boundBy: 0)
        XCTAssertTrue(item.waitForExistence(timeout: 5), "effort levels load")
        snapshot(app, "effort-menu")
        item.tap()
        XCTAssertTrue(input.waitForExistence(timeout: 5))
        XCTAssertEqual(app.state, .runningForeground)
        chip.tap()
        XCTAssertTrue(app.collectionViews.buttons.element(boundBy: 0).waitForExistence(timeout: 5))
        XCTAssertEqual(app.state, .runningForeground)
    }

    func testModelChipNamesAModelAtOnce() {
        let app = launch(["-route", "new"])
        let chip = app.buttons["composer-chip-model"]
        XCTAssertTrue(chip.waitForExistence(timeout: 10))
        XCTAssertFalse(chip.label.contains("Claude Code"), "chip shows a model, got \(chip.label)")
    }

    func testNewSessionRemembersDraftWhenClosed() {
        let app = launch()
        let input = app.textViews["composer-input"]
        XCTAssertTrue(input.waitForExistence(timeout: 10))
        input.tap()
        input.typeText("Half-written idea")
        let effort = app.buttons["composer-chip-effort"]
        XCTAssertTrue(effort.waitForExistence(timeout: 5))
        effort.tap()
        app.buttons["Low"].firstMatch.tap()
        XCTAssertTrue(effort.label.contains("Low"))

        openDrawer(app)
        app.cells["session-thread-deploy"].tap()
        XCTAssertTrue(app.scrollViews["transcript"].waitForExistence(timeout: 10))
        openDrawer(app)
        app.buttons["new-session"].tap()
        XCTAssertTrue(input.waitForExistence(timeout: 5))
        XCTAssertEqual(input.value as? String, "Half-written idea", "typed text comes back")
        XCTAssertTrue(app.buttons["composer-chip-effort"].label.contains("Low"), "picked effort comes back")

        app.buttons["composer-send"].tap()
        XCTAssertTrue(app.scrollViews["transcript"].waitForExistence(timeout: 10))
        openDrawer(app)
        app.buttons["new-session"].tap()
        XCTAssertTrue(input.waitForExistence(timeout: 5))
        XCTAssertNotEqual(input.value as? String, "Half-written idea")
    }

    func testEffortPickerInNewSession() {
        let app = launch(["-route", "new"])
        let chip = app.buttons["composer-chip-effort"]
        XCTAssertTrue(chip.waitForExistence(timeout: 10))
        chip.tap()
        let item = app.collectionViews.buttons.element(boundBy: 0)
        XCTAssertTrue(item.waitForExistence(timeout: 5))
        item.tap()
        XCTAssertTrue(chip.waitForExistence(timeout: 5))
        XCTAssertEqual(app.state, .runningForeground)
    }

    func testAttachMenuOpens() {
        for route in [["-route", "thread:thread-deploy"], ["-route", "new"]] {
            let app = launch(route)
            let attach = app.buttons["composer-attach"]
            XCTAssertTrue(attach.waitForExistence(timeout: 10))
            attach.tap()
            XCTAssertTrue(app.buttons["Photo Library"].waitForExistence(timeout: 5), "attach menu opens (\(route))")
            snapshot(app, "attach-menu")
            app.terminate()
        }
        let app = launch(["-route", "thread:thread-deploy"])
        let input = app.textViews["composer-input"]
        XCTAssertTrue(input.waitForExistence(timeout: 10))
        input.tap()
        input.typeText("Draft")
        app.buttons["composer-attach"].tap()
        XCTAssertTrue(app.buttons["Photo Library"].waitForExistence(timeout: 5), "attach menu opens from the card")
    }

    func testModelPickerInSession() {
        let app = launch(["-route", "thread:thread-deploy"])
        let input = app.textViews["composer-input"]
        XCTAssertTrue(input.waitForExistence(timeout: 10))
        input.tap()
        let chip = app.buttons["composer-chip-model"]
        XCTAssertTrue(chip.waitForExistence(timeout: 5))
        chip.tap()
        let lists = app.collectionViews.matching(NSPredicate(format: "identifier BEGINSWITH 'model-picker-list'"))
        XCTAssertTrue(lists.firstMatch.waitForExistence(timeout: 5), "the picker opens")
        let list = lists.allElementsBoundByIndex.first { $0.isHittable } ?? lists.firstMatch
        let row = list.cells.matching(NSPredicate(format: "identifier BEGINSWITH 'model-picker-row-'")).element(boundBy: 1)
        XCTAssertTrue(row.waitForExistence(timeout: 5), "models load")
        let picked = row.label.components(separatedBy: ", ").first ?? row.label
        row.tap()
        expectation(for: NSPredicate(format: "label == %@", picked), evaluatedWith: chip)
        waitForExpectations(timeout: 5)
        XCTAssertEqual(app.state, .runningForeground)
    }

    func testModelPickerSwitchesProviderWhereTheHostCan() {
        let app = launch(["-route", "thread:thread-tabs"])
        let input = app.textViews["composer-input"]
        XCTAssertTrue(input.waitForExistence(timeout: 10))
        input.tap()
        let chip = app.buttons["composer-chip-model"]
        XCTAssertTrue(chip.waitForExistence(timeout: 5))
        let before = chip.label
        chip.tap()
        let claude = app.buttons["model-picker-tab-claude-code"]
        XCTAssertTrue(claude.waitForExistence(timeout: 5), "other providers have tabs")
        XCTAssertTrue(app.buttons["model-picker-tab-codex"].exists)
        snapshot(app, "model-picker")
        app.collectionViews["model-picker-list-codex"].swipeLeft()
        expectation(for: NSPredicate(format: "isSelected == true"), evaluatedWith: claude)
        waitForExpectations(timeout: 5)
        app.buttons["model-picker-tab-codex"].tap()
        expectation(for: NSPredicate(format: "isSelected == true"), evaluatedWith: app.buttons["model-picker-tab-codex"])
        waitForExpectations(timeout: 5)
        claude.tap()
        let row = app.collectionViews["model-picker-list-claude-code"].cells.matching(NSPredicate(format: "identifier BEGINSWITH 'model-picker-row-'")).element(boundBy: 0)
        XCTAssertTrue(row.waitForExistence(timeout: 5), "Claude's models load")
        let picked = row.label.components(separatedBy: ", ").first ?? row.label
        row.tap()
        expectation(for: NSPredicate(format: "label == %@", picked), evaluatedWith: chip)
        waitForExpectations(timeout: 5)
        XCTAssertNotEqual(chip.label, before)

        let older = launch(["-route", "thread:thread-blog"])
        let field = older.textViews["composer-input"]
        XCTAssertTrue(field.waitForExistence(timeout: 10))
        field.tap()
        older.buttons["composer-chip-model"].tap()
        XCTAssertTrue(older.collectionViews.matching(NSPredicate(format: "identifier BEGINSWITH 'model-picker-list'")).firstMatch.waitForExistence(timeout: 5))
        XCTAssertFalse(older.buttons["model-picker-tab-codex"].exists, "an older host keeps its provider")
        XCTAssertTrue(older.staticTexts["This computer needs a newer Pacific to switch provider."].exists)
        XCTAssertTrue(older.cells.matching(NSPredicate(format: "identifier BEGINSWITH 'model-picker-row-' AND value == 'Current'")).firstMatch.waitForExistence(timeout: 5), "the default model is ticked")
        older.buttons["model-picker-close"].tap()
        XCTAssertNotEqual(older.buttons["composer-chip-model"].label, "Claude Code", "the chip names the default model, not the provider")
    }

    func testModelPickerWithEveryProviderKeepsTheChosenOneInView() {
        let app = launch(["-route", "thread:thread-tabs", "-all-providers"])
        let input = app.textViews["composer-input"]
        XCTAssertTrue(input.waitForExistence(timeout: 10))
        input.tap()
        app.buttons["composer-chip-model"].tap()
        let first = app.buttons["model-picker-tab-codex"]
        XCTAssertTrue(first.waitForExistence(timeout: 5))
        snapshot(app, "picker-every-provider-start")
        for id in ["claude-code", "opencode", "cursor", "devin", "grok"] {
            app.collectionViews.matching(NSPredicate(format: "identifier BEGINSWITH 'model-picker-list'"))
                .allElementsBoundByIndex.first { $0.isHittable }?.swipeLeft()
            let tab = app.buttons["model-picker-tab-\(id)"]
            expectation(for: NSPredicate(format: "isSelected == true AND isHittable == true"), evaluatedWith: tab)
            waitForExpectations(timeout: 5)
        }
        snapshot(app, "picker-every-provider-middle")
        app.buttons["model-picker-tab-hermes"].tap()
        expectation(for: NSPredicate(format: "isSelected == true AND isHittable == true"), evaluatedWith: app.buttons["model-picker-tab-hermes"])
        waitForExpectations(timeout: 5)
    }

    func testScrollingUpWhileStreamingStaysPut() {
        let app = launch(["-route", "thread:thread-veil", "-big", "-longreply"], fast: false)
        let input = app.textViews["composer-input"]
        XCTAssertTrue(input.waitForExistence(timeout: 10))
        input.tap()
        input.typeText("Walk me through the veil")
        app.buttons["composer-send"].tap()
        let transcript = app.scrollViews["transcript"]
        sleep(2)
        let from = transcript.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.3))
        from.press(forDuration: 0.05, thenDragTo: transcript.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.75)), withVelocity: .slow, thenHoldForDuration: 0.1)
        sleep(3)
        XCTAssertTrue(app.buttons["jump-to-latest"].isHittable, "stays scrolled up while the reply streams")
        snapshot(app, "scrolled-up-streaming")
    }

    func testToolGroupsRenderLikeDesktop() {
        let app = launch(["-route", "thread:thread-veil", "-big"])
        let transcript = app.scrollViews["transcript"]
        XCTAssertTrue(transcript.waitForExistence(timeout: 10))
        for _ in 0..<1 {
            let expand = app.buttons["Expand"].firstMatch
            guard expand.exists, expand.isHittable else { break }
            expand.tap()
            sleep(1)
        }
        snapshot(app, "tool-groups")
        let details = app.buttons.matching(identifier: "Show details")
        if details.count > 1 {
            details.element(boundBy: 1).tap()
            sleep(1)
            snapshot(app, "tool-row-detail")
        }
        app.terminate()
        let live = launch(["-route", "thread:thread-home"], fast: false)
        let input = live.textViews["composer-input"]
        XCTAssertTrue(input.waitForExistence(timeout: 10))
        input.tap()
        input.typeText("Refactor the layout pass")
        live.buttons["composer-send"].tap()
        for k in 0..<6 {
            sleep(1)
            snapshot(live, "live-tools-\(k)")
        }
    }

    func testCancelledSwipeBackKeepsStreaming() {
        let app = launch(["-route", "thread:thread-deploy"], fast: false)
        let input = app.textViews["composer-input"]
        XCTAssertTrue(input.waitForExistence(timeout: 10))
        input.tap()
        input.typeText("Summarize the launch post in three bullets.")
        app.buttons["composer-send"].tap()
        sleep(1)
        let window = app.windows.firstMatch
        let start = window.coordinate(withNormalizedOffset: CGVector(dx: 0.01, dy: 0.5))
        start.press(forDuration: 0.05, thenDragTo: window.coordinate(withNormalizedOffset: CGVector(dx: 0.3, dy: 0.5)), withVelocity: .slow, thenHoldForDuration: 0.3)
        sleep(1)
        XCTAssertTrue(input.exists, "still on the session")
        XCTAssertFalse(app.buttons["new-session"].isHittable, "no bottom bar over the session")
        XCTAssertTrue(app.staticTexts.matching(identifier: "row-markdown").element(boundBy: 0).waitForExistence(timeout: 20))
        XCTAssertTrue(app.buttons["Send message"].waitForExistence(timeout: 40), "turn settles (updates still arriving)")
    }

    func testTapOutsideMinimizesComposer() {
        let app = launch(["-route", "thread:thread-deploy"])
        let input = app.textViews["composer-input"]
        XCTAssertTrue(input.waitForExistence(timeout: 10))
        input.tap()
        input.typeText("Half-written thought")
        XCTAssertTrue(app.keyboards.firstMatch.waitForExistence(timeout: 3))
        XCTAssertTrue(app.buttons["composer-chip-model"].isHittable, "card toolbar while composing")
        app.scrollViews["transcript"].coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.35)).tap()
        XCTAssertTrue(app.keyboards.firstMatch.waitForNonExistence(timeout: 3), "keyboard dismissed")
        sleep(1)
        XCTAssertFalse(app.buttons["composer-chip-model"].isHittable, "composer rests as the capsule")
        XCTAssertTrue((input.value as? String ?? "").hasPrefix("Half-written"), "draft kept")
        snapshot(app, "composer-minimized")
    }

    func testQueueSurvivesNavigatingAway() {
        let app = launch(["-route", "thread:thread-home", "-longreply"], fast: false)
        let input = app.textViews["composer-input"]
        XCTAssertTrue(input.waitForExistence(timeout: 10))
        input.tap()
        input.typeText("Write a long reply please.")
        app.buttons["composer-send"].tap()
        XCTAssertTrue(app.buttons["Stop response"].waitForExistence(timeout: 5))
        input.tap()
        input.typeText("Then add a TL;DR.")
        app.buttons["Queue message"].tap()
        XCTAssertTrue(app.buttons["More queue actions"].waitForExistence(timeout: 5))
        openDrawer(app)
        let accessory = app.buttons["new-session"]
        XCTAssertTrue(accessory.waitForExistence(timeout: 5))
        XCTAssertGreaterThan(accessory.frame.minY, app.windows.firstMatch.frame.height * 0.6, "compose sits in the drawer footer")
        app.cells["session-thread-home"].firstMatch.tap()
        let more = app.buttons["More queue actions"]
        XCTAssertTrue(more.waitForExistence(timeout: 5))
        XCTAssertTrue(more.isHittable, "queue shows again after coming back")
        snapshot(app, "queue-after-return")
    }

    func testWallpaperSettings() throws {
        let path = "/tmp/wall-test.png"
        try XCTSkipUnless(FileManager.default.fileExists(atPath: path), "needs a host image at \(path)")
        let app = launch(["-wallpaper", path, "-wallpaper-effect", "halftone", "-route", "more"])
        XCTAssertTrue(app.navigationBars["Settings"].waitForExistence(timeout: 10))
        let effect = app.staticTexts["Effect"]
        for _ in 0..<4 where !effect.isHittable { app.swipeUp() }
        XCTAssertTrue(effect.waitForExistence(timeout: 5))
        XCTAssertTrue(app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH 'Halftone'")).firstMatch.exists)
        snapshot(app, "wallpaper-settings")
        let remove = app.staticTexts["Remove Wallpaper"]
        let limit = app.windows.firstMatch.frame.height * 0.7
        for _ in 0..<4 where remove.frame.maxY > limit { app.swipeUp() }
        remove.tap()
        XCTAssertTrue(app.staticTexts["Choose Wallpaper…"].waitForExistence(timeout: 5))
        XCTAssertFalse(app.staticTexts["Effect"].exists)
    }

    func testNewSessionHeadlineStaysAboveComposer() {
        let app = launch(["-route", "new"])
        let hero = app.staticTexts["What are we building?"]
        XCTAssertTrue(hero.waitForExistence(timeout: 5))
        app.textViews["composer-input"].tap()
        XCTAssertTrue(app.keyboards.firstMatch.waitForExistence(timeout: 5))
        sleep(1)
        let composer = app.textViews["composer-input"]
        XCTAssertLessThan(hero.frame.maxY, composer.frame.minY - 8, "headline clear of the composer")
        snapshot(app, "new-session-headline")
    }

    func testImageUploadShowsRingOnThumbnail() {
        let size = CGSize(width: 240, height: 180)
        UIPasteboard.general.image = UIGraphicsImageRenderer(size: size).image { ctx in
            UIColor.systemTeal.setFill(); ctx.fill(CGRect(origin: .zero, size: size))
            UIColor.systemPink.setFill(); ctx.fill(CGRect(x: 60, y: 40, width: 120, height: 100))
        }
        let app = launch(["-route", "thread:thread-deploy"], fast: false)
        let input = app.textViews["composer-input"]
        XCTAssertTrue(input.waitForExistence(timeout: 10))
        app.buttons["composer-attach"].tap()
        let paste = app.buttons["Paste Image"]
        XCTAssertTrue(paste.waitForExistence(timeout: 5))
        paste.tap()
        let allow = XCUIApplication(bundleIdentifier: "com.apple.springboard").buttons["Allow Paste"]
        if allow.waitForExistence(timeout: 2) { allow.tap() }
        input.tap()
        input.typeText("What's in this image?")
        app.buttons["composer-send"].tap()
        let ring = app.descendants(matching: .any)["upload-progress"].firstMatch
        XCTAssertTrue(ring.waitForExistence(timeout: 5), "ring on the pending thumbnail")
        snapshot(app, "upload-ring")
        XCTAssertFalse(app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH 'Uploading'")).firstMatch.exists, "no upload banner")
        XCTAssertTrue(app.staticTexts.matching(identifier: "row-markdown").element(boundBy: 0).waitForExistence(timeout: 20), "the turn runs once uploaded")
    }

    func testSendGlidesPromptToTopWithRunway() {
        let app = launch(["-route", "thread:thread-veil", "-big"], fast: false)
        let input = app.textViews["composer-input"]
        XCTAssertTrue(input.waitForExistence(timeout: 10))
        input.tap()
        input.typeText("Runway check: summarize the veil work")
        app.buttons["composer-send"].tap()
        let prompt = app.descendants(matching: .any).matching(NSPredicate(format: "label BEGINSWITH 'You: Runway check'")).firstMatch
        XCTAssertTrue(prompt.waitForExistence(timeout: 5))
        sleep(1)
        let top = app.scrollViews["transcript"].frame.minY
        XCTAssertLessThan(prompt.frame.minY - top, 200, "prompt glided to the top of the transcript")
        snapshot(app, "runway")
        XCTAssertFalse(app.buttons["jump-to-latest"].isHittable, "held runway is 'the bottom'")
    }

    func testPullToRefreshEnds() {
        let app = launch(["-route", "threads"])
        let list = app.collectionViews.firstMatch
        let first = app.cells["section-pinned"]
        XCTAssertTrue(first.waitForExistence(timeout: 10))
        sleep(1)
        let restingY = first.frame.minY
        let start = list.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.25))
        start.press(forDuration: 0.05, thenDragTo: list.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.85)))
        sleep(4)
        XCTAssertEqual(first.frame.minY, restingY, accuracy: 4, "refresh ended and the list settled back")
    }
}

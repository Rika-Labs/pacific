import XCTest

final class TransitionTourTests: XCTestCase {
    func testTour() {
        let app = XCUIApplication()
        app.launchArguments = ["-demo"]
        app.launch()
        XCTAssertTrue(app.buttons["sidebar-toggle"].waitForExistence(timeout: 10))
        app.buttons["sidebar-toggle"].tap()
        XCTAssertTrue(app.staticTexts["Threads"].waitForExistence(timeout: 5))
        sleep(1)
        app.cells.matching(identifier: "session-thread-cjk").firstMatch.tap()
        XCTAssertTrue(app.scrollViews["transcript"].waitForExistence(timeout: 5))
        sleep(2)
        app.buttons["sidebar-toggle"].tap()
        sleep(1)
        app.buttons["bottom-settings"].tap()
        sleep(1)
        app.navigationBars["Settings"].buttons.firstMatch.tap()
        sleep(1)
        app.buttons["sidebar-toggle"].tap()
        sleep(1)
        let list = app.collectionViews.firstMatch
        list.swipeUp(velocity: .slow)
        sleep(1)
        list.swipeDown(velocity: .slow)
        sleep(1)
        app.buttons["new-session"].tap()
        sleep(1)
    }
}

extension TransitionTourTests {
    func testPushPop() {
        let app = XCUIApplication()
        app.launchArguments = ["-demo", "-route", "threads"]
        app.launch()
        XCTAssertTrue(app.staticTexts["Threads"].waitForExistence(timeout: 10))
        sleep(1)
        app.cells.matching(identifier: "session-thread-cjk").firstMatch.tap()
        sleep(2)
        app.buttons["sidebar-toggle"].tap()
        sleep(1)
    }
}

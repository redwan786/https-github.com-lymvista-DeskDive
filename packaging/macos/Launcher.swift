import AppKit

// Finder supplies closed stdin. Own a private pipe for precisely the lifetime
// of one normal "run --text-only" session. EOF takes the CLI's shutdown path.
final class Launcher: NSObject, NSApplicationDelegate {
    private let child = Process()
    private let input = Pipe()
    private var status: NSStatusItem?
    private var quitting = false

    func applicationDidFinishLaunching(_ notification: Notification) {
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        status = item
        if let icon = NSImage(named: "DeskDiveTemplate") {
            icon.isTemplate = true
            item.button?.image = icon
        } else {
            item.button?.title = "DD"
        }
        item.button?.toolTip = "DeskDive"
        item.button?.setAccessibilityLabel("DeskDive")
        let menu = NSMenu()
        menu.addItem(withTitle: "Quit DeskDive", action: #selector(NSApplication.terminate(_:)),
                     keyEquivalent: "q")
        item.menu = menu

        child.executableURL = Bundle.main.bundleURL.appendingPathComponent("Contents/Helpers/deskdive")
        child.arguments = ["run", "--text-only"]
        child.standardInput = input
        child.standardOutput = FileHandle.nullDevice
        child.standardError = FileHandle.nullDevice
        child.terminationHandler = { process in
            DispatchQueue.main.async {
                if self.quitting {
                    NSApp.reply(toApplicationShouldTerminate: true)
                } else {
                    if process.terminationStatus != 0 { self.showError() }
                    NSApp.terminate(nil)
                }
            }
        }
        do {
            try child.run()
        } catch {
            showError()
            NSApp.terminate(nil)
        }
    }

    private func showError() {
        let alert = NSAlert()
        alert.messageText = "DeskDive could not run the desktop session."
        alert.informativeText = "Check desktop permissions and model configuration with deskdive doctor."
        alert.runModal()
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard child.isRunning else { return .terminateNow }
        if !quitting {
            quitting = true
            input.fileHandleForWriting.closeFile()
        }
        return .terminateLater
    }
}

let launcher = Launcher()
let app = NSApplication.shared
app.delegate = launcher
app.run()

# TabTile

[简体中文](README.zh-CN.md)

TabTile arranges windows with keyboard shortcuts and switches between individual windows, on both macOS and Windows.

## Why TabTile

- **One app for layout and switching.** Snap windows into place with shortcuts and switch between windows with ⌘Tab or Alt+Tab, without running two separate tools.
- **Built for macOS and Windows.** Both platforms share the core layout, switching, and settings experience: a universal build for Apple Silicon and Intel Macs, and native x64 and ARM64 builds for Windows. Default shortcuts follow each platform's conventions.
- **Light on resources.** Written in Rust on native system APIs. In 10-minute idle tests of the release build in macOS and Windows 11 ARM64 virtual machines, the background process used less than 20 MB of memory and under 0.6 seconds of CPU time. Settings run in a separate process that exits when you close the window.
- **Switch windows, not just apps.** The switcher lists windows on other desktops and in full-screen apps. Choose app icons, window thumbnails, or a title list, and set up several shortcuts, each with its own filters.
- **Switch browser tabs too.** Press the "current app" switcher shortcut (⌘\` on macOS, Win+\` on Windows) in a browser to list the tabs of all its windows, then switch to a tab or close it with W; press ←/→ to jump between windows. Works with Chrome, Edge, and Safari on macOS and with Chrome and Edge on Windows, including the vertical tab strips of Chrome and Edge. Each switcher shortcut has its own **Show browser tabs** setting, on by default.
- **38 layout actions.** Halves, corners, thirds, fourths, sixths, maximize, center, grow and shrink, and move to an edge. For halves and corners, pressing the same shortcut again cycles the size through ½, ⅔, and ⅓; thirds and fourths step through positions.
- **Send a window to any display.** Besides moving to the next or previous display, you can set a shortcut for "Move to Display N" to move the current window to that display, keeping its relative position and size. The Displays page in settings draws your displays as they are arranged and numbers them left to right, then top to bottom; while that page is open, each screen shows its number in large type in the top-left corner. These shortcuts are unassigned by default.
- **Hyper Key.** Turn a key you rarely use, such as Caps Lock, into ⌃⌥⇧⌘ (Ctrl+Alt+Shift+Win on Windows) while you hold it. Shortcuts show it as ✦. When you turn it on, TabTile can change your layout shortcuts to ✦ plus their current key in one step, and change them back when you turn it off. Off by default. See [Hyper Key](#hyper-key).
- **Move and resize with the mouse.** Hold the modifier keys and move the mouse to move or resize the window under the pointer, without clicking.
- **Focus follows the mouse.** Optionally, the window under the resting pointer comes to the front and takes focus, with conditions such as "only when moving to another display". Off by default.
- **Ready to use.** Sensible default shortcuts, a setup guide on first launch, and an English or Simplified Chinese interface.
- **No administrator rights on Windows.** The installer installs for the current user only.
- **Free, open source, and private.** Apache-2.0 licensed with no telemetry. It checks GitHub for a new version once a day, which you can turn off in Settings.

| macOS | Windows |
| --- | --- |
| ![Using layout shortcuts and the window switcher on macOS](docs/images/macos-demo.gif) | ![Using layout shortcuts and the window switcher on Windows](docs/images/windows-demo.gif) |

| macOS · Window switcher settings | Windows · Layout shortcuts |
| --- | --- |
| ![Window switcher settings on macOS showing three switcher styles](docs/images/macos-switcher-en.png) | ![Layout shortcuts on Windows showing half-screen and corner layouts](docs/images/windows-layout-en.png) |

## System requirements

| Platform | OS version | Processor |
| --- | --- | --- |
| macOS | macOS 14 or later | Apple Silicon, Intel |
| Windows | Windows 10 21H2 or later, Windows 11 | x64, ARM64 |

## Download and install

Download the file for your device from [Releases](https://github.com/Jason213/TabTile/releases). Each release includes `SHA256SUMS.txt` for checking the downloads.

| File | Installation |
| --- | --- |
| `TabTile-<version>-macos-universal.dmg` | Open the disk image, drag `TabTile.app` into Applications, and open the app. |
| `TabTile-<version>-windows-<x64\|arm64>-setup.exe` | Choose the installer for your architecture. It installs for the current user in `%LOCALAPPDATA%\Programs\TabTile` and adds a Start menu shortcut. |
| `TabTile-<version>-windows-<x64\|arm64>.zip` | Choose the archive for your architecture, extract the whole folder, and run `tabtile.exe` from it. |

### First launch

- **macOS**. The app is signed with the project's own certificate and is not notarized by Apple. If macOS blocks the first launch, confirm that you downloaded it from Releases. Open **System Settings → Privacy & Security**, click **Open Anyway** next to the TabTile message, and follow the confirmation prompt. [Apple Support](https://support.apple.com/en-us/102445)
- **Windows**. The installer and executables are not code-signed. If Microsoft Defender SmartScreen shows **Windows protected your PC**, confirm that you downloaded the file from Releases and that it matches `SHA256SUMS.txt`, then choose **More info → Run anyway**.

Once TabTile is running, open Settings from the menu bar or system tray. If you hide the icon, open TabTile again to bring up Settings.

### Updating TabTile

**If you run 1.1.6 or earlier, upgrade manually once** using the newest installer or disk image from [Releases](https://github.com/Jason213/TabTile/releases). The portable Windows zip always requires a manual update. Quit TabTile and extract the new archive before restarting.

On macOS and in the installed Windows edition, click the update notification, the menu item, or **Install update** under **Settings → About**. The update window shows the release notes. Confirm the download and installation there. Sparkle on macOS and WinSparkle on Windows verify the package’s Ed25519 signature before installation. TabTile reopens after a successful update.

Skipping a version stops reminders until a newer version appears. For a manual download, choose **View download page** next to **Install update** in **About**. If no update is shown, **Check for Updates** opens the latest release page. When in-app updates are unavailable, including when you start with `--config`, the update controls open the download page.

## macOS permissions

- **Accessibility** is required to manage windows and enable shortcuts. On first launch, follow the TabTile setup guide to **System Settings → Privacy & Security → Accessibility** and turn on TabTile.
- **Screen Recording** is needed only for the thumbnail switcher style. You can skip it if you use app icons or the title list. Open the relevant system settings from **Permissions** in TabTile. The system may call this permission **Screen & System Audio Recording**. macOS may also ask you to confirm screen access when TabTile starts; choose **Allow** to keep thumbnails.
- **After an upgrade**, if shortcuts stop working or thumbnails disappear, open **Permissions** in TabTile and turn TabTile back on in the relevant system setting. If the old entry is still enabled but TabTile reports that permission is missing, remove the old entry, add the current `TabTile.app`, and enable it.

## Browser tabs

TabTile reads tabs through the system accessibility interfaces (Accessibility on macOS, UI Automation on Windows). It does not use browser extensions or remote debugging, it only looks at the tab strip and not at page content, and tab titles are not written to the logs.

In vertical tab strips, and in horizontal ones crowded with tabs, background tabs have no close button. To close one of them, TabTile selects it first, closes it, and then switches back to the tab that was current. If the browser still shows no close button on the selected tab (Chrome's horizontal strip does this once tabs get very narrow), TabTile switches back and reports that it couldn't close the tab.

Known limitations:

- **Windows**: reading tabs turns on the browser's native accessibility support. Chrome and Edge then show **Native accessibility API support** as enabled on `chrome://accessibility` or `edge://accessibility`. UI Automation turns this on as soon as it touches a browser window. While reading, TabTile does not walk into the web content area.
- When a window has more tabs than its tab strip can show, the browser only exposes the visible tabs. If the current tab is among them, the list lacks the hidden tabs without a notice; otherwise that window counts as unreadable and a notice is shown.
- Pinned tabs are not recognized. W tries to close them like any other tab; if the browser shows no close button on a pinned tab, TabTile reports that it couldn’t close the tab.
- On macOS, tabs of windows on other desktops cannot be read, so those windows are not in the tab list.

## App Function Keys on macOS

Open **Settings → App Function Keys** and choose a running app or application file. Click the **Input** field and press F1–F12 with optional modifiers. During recording, supported keyboards temporarily send standard function keys.

- **Standard F key** sends the original combination to the frontmost app without Fn. To send a different shortcut, click the **Output** field and press the combination.
- Expand **Manual setup** to choose the input key and modifiers. For keyboards without physical F13–F20 keys, choose one from the output list and check any required modifiers. To type a shortcut, select **Custom** and join modifiers (`ctrl`, `alt`, `shift`, `cmd`) and a physical key name with `+`. If the field shows **Invalid shortcut**, correct or clear the output before saving.
- Press Esc, leave the page, switch apps or wait about 15 seconds to cancel recording and keep the previous value. To clear a combination, hover over the field and click the clear button, or focus the field and press Delete or Backspace. Clearing the input disables saving until you set another key. Clearing the output restores **Standard F key**.

Recording fills in the form. Click **Save rule** to apply it. **Load** edits an existing rule. Saving the same input for the same app updates its output. A different input adds a rule. There are no rules by default. Other keys keep their usual controls. Switching apps applies the new app’s rules or restores the original controls.

**Reset form** clears the selected app and input, restores **Standard F key** as the output and leaves saved rules intact. See the [configuration and IPC reference](docs/FUNCTION_KEYS.md) for the message format.

For a diff viewer that uses F7 and ⇧F7 to navigate differences and F16 to open the editor, try these bindings.

| Input | Output field | Result |
| --- | --- | --- |
| F7 | Standard F key | Standard F7, preserving Shift for ⇧F7 |
| F4 | `f16` | Open the current file |
| ⇧F4 | `shift+f16` | Send ⇧F16 |
| F8 | `cmd+shift+right_bracket` | Send ⌘⇧] |

Other modifier combinations of a selected key send that standard F key with the original modifiers. The app must support the output shortcut. The optional `function_keys` configuration array uses full bundle identifiers, for example `[{"app":"com.example.viewer","from":"f7","to":"f7"}]`. Windows preserves these rules without applying them.

- Accessibility access is required. Enabling TabTile Hyper Key pauses this feature because Hyper Key writes a global mapping table. Avoid assigning the same keys in other remappers.
- TabTile adds temporary mappings only on physical keyboards with a recognized connection type and a macOS top-row table. Other keyboards can still send standard F keys to macOS.
- If a rule does not work, return to **App Function Keys** to see the latest mapping notice. TabTile lists the F keys it skipped because of conflicts and leaves existing mappings in place. Switch back to the target app after resolving a conflict to try again.
- Pausing, locking the screen or quitting normally removes the temporary mappings. After a crash or forced quit, reopen TabTile to restore mappings from `function-keys.recovery` for the current boot session. If recovery fails, quit other remappers and restart macOS.
- If a keyboard has multiple copies of a temporary mapping, TabTile cannot tell which copy it owns. It pauses recovery for that keyboard and keeps the record to avoid removing another app’s mapping.
- If the recovery file is damaged, TabTile checks each keyboard for leftover mappings. Hyper Key can start when the check confirms none remain. Otherwise TabTile keeps the record and defers Hyper Key activation.

## Hyper Key

Choose the key at the top of **Layout shortcuts** in Settings. Hold it and press another key to press that key with ⌃⌥⇧⌘ (Ctrl+Alt+Shift+Win on Windows). Combinations that TabTile uses run its actions; the rest go to the app in front. When Caps Lock is the Hyper Key, tapping it alone can keep its usual job (on macOS this includes switching input sources with Caps Lock), or do nothing. The modifier keys on either side also work as the Hyper Key. The one you choose stops acting as a regular modifier, so use the same key on the other side for your usual shortcuts and capital letters. On Windows, choosing Left Win means the Start menu and Win shortcuts stop working unless your keyboard has a right Win key, and Left Alt has no replacement on layouts where Right Alt is AltGr.

On macOS, TabTile remaps the key in the system key-remapping table to a function key (the relay key: F17–F20, F20 by default) and recognizes that key as the Hyper Key. It restores the key when you turn Hyper Key off or quit TabTile. If another Hyper tool also relays through a function key, give the two tools different relay keys, or each will treat the other's key as its own Hyper Key. While an app from **App exceptions** (such as a virtual machine or remote desktop) is in front, Hyper Key steps aside and the key works as usual.

Known limitations:

- On macOS, Hyper Key doesn't work while a password field or another secure text field has focus.
- If two apps use the same key as their Hyper Key, only one of them works.
- On Windows, Hyper Key doesn't work while a window running as administrator is in front; the key works as usual there.
- If TabTile quits unexpectedly on macOS, the key stays remapped until TabTile starts again.
- On Windows, the system reserves some four-modifier combinations. ✦ combinations that TabTile doesn't use, such as ✦W and ✦X, may open apps through these system shortcuts.
- A key you press before releasing the Hyper Key counts as a ✦ combination.

## Uninstall and local data

| Installation type | Uninstall |
| --- | --- |
| macOS | Quit TabTile and remove `TabTile.app` from Applications. |
| Windows installer | Uninstall TabTile under **Settings → Apps**, or run the uninstaller in the installation folder. |
| Windows portable | If you enabled launch at login, turn it off in TabTile Settings. Quit TabTile and delete the extracted folder. |

Uninstalling keeps `config.json` and the `logs/` directory at the following locations. You can reuse the configuration after reinstalling.

| Platform | Configuration directory |
| --- | --- |
| macOS | `~/Library/Application Support/TabTile` |
| Windows | `%APPDATA%\TabTile` |

## Build from source

Use Rust **1.100.0**. On macOS, install the Xcode command-line tools. On Windows, install Visual Studio Build Tools with the C++ tools and the Windows SDK. Run these commands from the source directory.

```sh
cargo build --workspace --locked
cargo test --workspace --locked
```

- **macOS**. Run `scripts/mac-selfsign-setup.sh` to create a local signing identity, then run `scripts/mac-app-bundle.sh` to create `target/TabTile.app`. The signing setup asks you to confirm in Keychain. Keep using the same identity so macOS keeps the Accessibility permission after each rebuild.
- **Windows**. Run `.\target\debug\tabtile.exe` in PowerShell. The settings executable is in the same directory. To build an installer and a portable zip, install [Inno Setup](https://jrsoftware.org/isinfo.php) 7, Python, and [cargo-about](https://github.com/EmbarkStudios/cargo-about) 0.9.3. Extract [WinSparkle 0.9.4](https://github.com/vslavik/winsparkle/releases/tag/v0.9.4) and run `packaging\windows\release.ps1 -Arch <x64|arm64> -AppName TabTile -AppId <app ID> -Version <version> -Iscc <path to ISCC.exe> -OutDir target\dist -WinSparkle <path to WinSparkle-0.9.4>` on a machine of that architecture. The app ID and version are in `scripts/app.env` and `Cargo.toml`.

To build the universal disk image on macOS, add both Rust targets with `rustup target add x86_64-apple-darwin aarch64-apple-darwin`, install Python 3 and cargo-about 0.9.3, and set up the signing identity above. Extract [Sparkle 2.11.1](https://github.com/sparkle-project/Sparkle/releases/tag/2.11.1) and run `SPARKLE_DIR="/path/to/extracted-directory" scripts/mac-release.sh`. The directory must contain `Sparkle.framework` and `LICENSE`. For integration tests, build `tabtile-itest` with `scripts/mac-itest-bundle.sh` and run `scripts/mac-run.sh <subcommand>`.

Releases are built by the GitHub Actions workflow in `.github/workflows/release.yml` when a version tag is pushed. See [docs/RELEASING.md](docs/RELEASING.md) for the release steps.

## Privacy

TabTile does not collect or upload usage data. Configuration and logs stay on your device. Automatic checks query GitHub for the latest release once a day after a successful check, with retries about once an hour after failures. The request includes the app version. You can turn checks and notifications off under **Settings → About**.

When you open the in-app update window, Sparkle or WinSparkle fetches the update feed from GitHub. It downloads the package only after you confirm. These requests include the app and updater versions, plus a platform identifier on Windows. Optional system profiling is disabled. As with any network connection, the server can see your IP address.

## Acknowledgements and third-party licenses

Thanks to [Slint](https://slint.dev/) for the settings UI framework. Notices for source code adapted from MIT-licensed projects, and the license conditions of Slint, are in [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).

The macOS disk image, Windows installer, and portable zip each include `THIRD-PARTY-LICENSES`, which lists the licenses of all bundled dependencies and the source code notices.

## License

TabTile is released under the [Apache License 2.0](LICENSE). If you redistribute TabTile or a modified version, keep the copyright and license notices and include the [NOTICE](NOTICE) file.

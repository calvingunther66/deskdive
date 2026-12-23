# macOS Setup and Display Capture

DeskDive ships prebuilt archives for macOS Apple Silicon (`aarch64-apple-darwin`, `11.21 MiB` stripped in `v0.4.2` local Apple M4 build) and Intel (`x86_64-apple-darwin`) alongside source builds via `cargo`.

## First launch and permissions

- **Gatekeeper on downloaded binaries**: If macOS warns on the downloaded `deskdive` binary because it is not notarized yet, inspect it in System Settings -> Privacy & Security (Open Anyway) or clear the quarantine attribute after verifying `SHA256SUMS`:
  ```sh
  xattr -d com.apple.quarantine "$(command -v deskdive)"
  ```
- **Screen Recording and Accessibility**: macOS prompts separately for Screen Recording (display capture) and Accessibility (pointer and keyboard control). After enabling DeskDive in System Settings -> Privacy & Security, quit and reopen your terminal or coding agent host so the updated permissions apply.
- **Notch, safe-area HUD, and menu bar tray**: DeskDive reads `NSScreen.safeAreaInsets` and AppKit `visibleFrame` automatically to keep the pill, popover, and bottom-right companion inside the usable display area. You can add extra top padding with `--hud-top-offset <PX>`. Left-clicking the monochrome template `NSStatusBar` icon opens Quick Controls; right-clicking opens the native menu.
- **Who has control**: While the agent acts, a soft orange glow surrounds every display, the agent's own orange pointer replaces the system cursor, and the menu bar helmet turns into an orange badge. Clicks ripple where they land. The glow dims between steps, when the agent may act again, and everything clears after 10 seconds without a step. Move the mouse and your normal cursor is back at once; taking over, pausing or stopping clears the rest. None of it appears in DeskDive's own screenshots. `tray-only` shows just the badge, and `--headless` shows nothing. Reduce Motion in System Settings turns off the breathing, easing and ripple growth.
- **Hiding the system cursor**: macOS lets only the frontmost application hide the cursor, so DeskDive sets an undocumented window server property (`SetsCursorInBackground`). If a macOS update removes it, both pointers show. The cursor returns when DeskDive exits, even after a crash.
- **System glass**: The Pill and Quick Controls use `NSGlassEffectView` on macOS 26 and later and the HUD material before that, with a dark scrim that keeps text legible over white windows. Confirmation cards stay opaque.
- **Headless runs (`--headless`)**: `deskdive run --headless`, `deskdive mcp --headless`, and `deskdive mcp --print-config` skip AppKit initialization when you do not need the floating HUD.

## Display capture (`ScreenCaptureKit` and Quartz fallback)

- Prebuilt release archives and source builds use `ScreenCaptureKit` (`SCScreenshotManager`) on macOS 14 and later with verified HUD window exclusion, and fall back to Quartz on older macOS releases.
- `ScreenCaptureKit` delivers sRGB, so wide-gamut displays need no CPU color conversion. Captures are still taken at full resolution and reduced by DeskDive: letting `ScreenCaptureKit` scale them aliases small text.
- Host and MCP screenshots use the system JPEG encoder (ImageIO), falling back to the portable one.
- Build from source with the macOS 14 SDK or newer. The Objective-C bridge (`build.rs`) defaults to an `11.0` deployment target, matching the release workflow.
- If you override `MACOSX_DEPLOYMENT_TARGET`, keep it below `14.0` to retain the runtime Quartz fallback on older systems.

## Talking to a coding agent

`deskdive listen` transcribes the microphone and prints one line for each thing you say to the agent:

- Say "hey Claude", then talk. The conversation stays open for 60 seconds after each sentence (`--window`), then needs the phrase again (`--wake`). Say "stop listening" to end.
- Speech outside a conversation is dropped and never printed. `--everything` prints it all, including other people and loudspeakers.
- `--microphone macbook` uses the first input with that in its name instead of the system input. AirPods that are not being worn send only silence.
- Transcription runs on this Mac with the macOS 26 speech model. DeskDive stores no audio and sends none; the printed lines go wherever your agent sends its input. The first run asks for microphone access for your terminal.

In Claude Code, type: `Monitor "deskdive listen". Each line is me speaking.` The agent then receives each line as it is spoken. A monitor lasts up to 30 minutes, so ask the agent to restart it when it ends. Spoken lines are not typed messages: anyone who says the wake phrase is heard, so keep approvals for risky actions typed.

`listen` is left out of builds made with an SDK older than macOS 26.

## Claude chats and Cowork

The Claude desktop app can give DeskDive to ordinary chats and Cowork tasks, with no Claude Code session. Quit Claude, add this to `mcpServers` in `~/Library/Application Support/Claude/claude_desktop_config.json`, then reopen it:

```json
"deskdive": { "command": "/Users/you/.local/bin/deskdive", "args": ["mcp", "--shared"] }
```

- `--shared` is required. Claude starts one copy for chats and another for Cowork, and without it the second one fails with "couldn't start for Cowork and Code sessions".
- Claude starts DeskDive under its own identity, so macOS asks for Screen Recording and Accessibility for `deskdive` itself, even if your terminal already has them. Allow Screen Recording first. macOS 27.4 does not list a command-line program under Accessibility by itself: drag `deskdive` from Finder into that list (System Settings may call it System & App Protection Override), or add it with **+**. DeskDive restarts itself once Accessibility is on.
- macOS ties both permissions to the code signature. A binary you build yourself is ad-hoc signed, so replacing it loses them, and the old switch can stay on without working: remove the entry with **−** and add it again. Sign each build with the same certificate and identifier to keep them: `codesign --force --identifier <your.identifier> --sign <certificate> deskdive`.
- Sessions started on the web or a phone reach local servers only through the desktop app, while it is open and the Mac is awake.
- Confirmation cards and Resume after a physical takeover are local on purpose. Nobody can approve them from a phone.
- The pill leaves the screen after a few seconds of idling, or after Stop. When a chat asks for the screen after a Stop, the pill returns with "Allow a new session?": press play to allow it. The chat cannot lift a Stop itself.

- DeskDive watches the keyboard and mouse only so that you can take over. It stops after a minute without work, and at once after Stop, so the menu bar no longer lists it as using them. The next request starts watching again before anything moves.

## Window focus

`focus_window` accepts a window ID, an application name, or a window title, in that order:

- An ID or title raises that exact window through Accessibility, then checks that it became the foreground window. Windows that cannot be told apart are refused rather than guessed.
- An application name selects its front window. Applications with no window on the visible Spaces (hidden, minimized, or on another Space) go through `open -a`.
- Titles are used only when no application has that name. If a window's title is also an application's name, pass its ID.
- Titles need Screen Recording permission. A window of an application whose name requires local confirmation, such as Terminal, cannot be focused by title or ID.

## Focused text-entry checks and IME (`v0.4.2`)

- **AX focus evidence**: DeskDive distinguishes unsupported attributes (`-25205`) from `kAXErrorNoValue` (`-25212`) across both the system-wide and foreground-application focus queries. Secure input, secure fields, conflicting focus, timeouts, `-25205`, and mixed results always block text entry while keeping key and button releases unblocked.
- **UnknownFocus confirmation**: By default (`[control] unknown_text_focus = "block"`), ambiguous focus blocks typing, printable keys, and paste. Opting into `"confirm"` offers a named single-operation local confirmation card only when both queries return `-25212` for the same stable foreground application and window, rechecking focus before each character and dismissing idle reviews on focus drift or protection.
- **Inline IME composition**: `NSTextInputClient` preedit, underline, selection range, replacement range, UTF-16 surrogate pairs, single commit, Escape cancellation, and hide/restore preservation are implemented with dual-architecture (`x86_64` `objc_msgSend_stret`, `arm64` `objc_msgSend`) calling conventions. Verified on bare-metal Apple Silicon M4 (`macOS 27.0`) across Pinyin and Japanese composition (including candidate selection, Escape cancellation, and focus-loss reset) as well as dual-`-25212` `UnknownFocus` confirmation with forged separate-process click rejection.

## Verified on Apple Silicon (v0.4.0 to v0.4.2)

Tested on bare-metal Apple M4 (`macOS 27.0` for `v0.4.2`, `macOS 27.3` for earlier `v0.4.0` / `v0.4.1` runs, 4K `3840x2160` 2x Retina, `1920x1080` pt):
- `v0.4.2` (`macOS 27.0`): `1,337` workspace tests plus `4/4` opt-in native Aqua tests (including `ime_input.m`), VideoToolbox 4K recording with secure-input blackout (`-91.0 dB`), `5.01 to 10.99 ms` takeover relinquishment across drag, calm-move, and wait cases, and 5-group stability/stress runs (`0` crash reports). Physical USB HID (`pid == 0`), multi-display spanning Retina capture, and Intel `x86_64` hardware runs remain outside single-display arm64 hardware testing (Intel binaries are built by GitHub Release CI).
- `v0.4.0` / `v0.4.1` (`macOS 27.3`): `250/250` core/native tests and `113/113` post-fix cross-platform suite green (including Unix IPC `SUN_LEN` fallback for long `$HOME` paths and scoped symlink checks for `/var -> /private/var`).
- Hardware-event relinquishment measured `5.57-10.63 ms p50` across drag, modifier, wait, confirm, and motor cases (`n = 10` each).
- Calm `300 ms` pre-click guard allows `2 px` drift and cancels cleanly at `3 px` user pointer movement.

## Multi-display opt-in verification

With two extended displays connected and Screen Recording permission granted, leave a visible window on screen and run the live opt-in tests from the repository root:

```sh
cargo test --locked --lib screen_capture_kit_ -- --ignored --test-threads=1
```

If a display disappears mid-run or `ScreenCaptureKit` cannot identify every requested HUD window, capture fails explicitly instead of returning stale coordinates or capturing the visible HUD. Pass `monitor_id` in `desktop_observe` to target a single display.

Multi-monitor notch layouts and non-standard Dock positions can still have edge cases; please report anything unexpected with `deskdive doctor --json`.

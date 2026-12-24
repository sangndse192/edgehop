# edgehop

[Tiếng Việt](README.md) | English

Use your Mac's keyboard and mouse to control a Linux machine over the network, much like Universal Control.
Push the pointer past the edge of the Mac's screen, and the mouse and keyboard move to Linux. Copied text, images and files
move with them.

![The pointer moves from the Mac's screen to Ubuntu, types there, then copies text and files between the two machines](docs/demo.gif)

*Animated illustration, not a screen recording.*

## Requirements

- **Mac:** Rust 1.89 or later, plus the Linux target: `rustup target add x86_64-unknown-linux-musl`.
- **Linux:** an x86_64 machine with systemd that you can reach over SSH and where you can use `sudo`. Clipboard sharing also
  needs the `xclip` package.
- **Network:** the Mac must be able to reach the Linux machine, over your local network or a VPN such as Tailscale.

Tested with macOS 27.3 on Apple silicon and Ubuntu 26.04 with GNOME 50 on Wayland. Other versions may work but have not
been tried.

## Setup

1. On the Mac, get the code, build it and create the shared key:

   ```sh
   git clone https://github.com/sangndse192/edgehop.git
   cd edgehop
   cargo build --release
   target/release/edgehop keygen
   ```
2. Create `~/.config/edgehop/config.toml`:

   ```toml
   agent = "<linux-ip>:24820"
   side = "right"          # where the Linux screen sits: left, right, top or bottom
   pointer_speed = 1.0
   scroll_speed = 1.0
   edge_resistance = 40    # raise this if you switch machines by accident
   ```
3. Copy the agent and the key to the Linux machine: `deploy/push-agent.sh <ssh-host>`.
4. On Linux, install the agent: `sudo ~/edgehop/install-agent.sh <linux-ip>:24820`.
5. On Linux, install clipboard sharing: `~/edgehop/install-clipboard.sh <linux-ip>:24821`. Run it without `sudo`, as the user
   who is logged in to the desktop. The port is always the agent's port plus 1. To do without clipboard sharing, skip this step
   and set `clipboard = false` in `config.toml`.
6. On the Mac, run `deploy/install-mac.sh`. It installs `~/Applications/Edgehop.app` and starts it at every login.
7. On the Mac, open System Settings > Privacy & Security > **System & App Protection Override** and allow **Edgehop** to control
   the entire Mac and all apps. Allowing only some apps is not enough. Before macOS 27.3 this section is called Accessibility.
8. Restart Edgehop so that it notices the permission:

   ```sh
   launchctl kickstart -k gui/$(id -u)/com.sangnguyen.edgehop
   ```

If the Mac has no Apple Development certificate, macOS forgets this permission each time you run `deploy/install-mac.sh`, and
you have to grant it again.

## Everyday use

- **Switch to Linux:** push the pointer against the edge of the screen (the right edge by default), or press
  `Ctrl+Option+Cmd+Space`.
- **Return to the Mac:** push the pointer back past the same edge, or press the shortcut again.
- **Copy and paste:** copy text, an image, files or folders on one machine, switch to the other and paste. The clipboard moves at
  the moment you switch, and only if it holds something new. Paste with `Cmd+V`, or with `Cmd+Shift+V` in a Linux terminal.
- **Files:** they are sent when you switch and can be pasted once they have arrived. The first time you copy a file from Desktop,
  Documents or Downloads, macOS asks whether Edgehop may access that folder. Received copies are kept in `~/.cache/edgehop` on
  Linux and `~/Library/Caches/com.sangnguyen.edgehop` on the Mac. Each machine keeps the latest three transfers.
- **Lost connection:** after 3 seconds without a reply, the Mac takes its keyboard and mouse back.

| Mac key | On Linux |
|---|---|
| Left Cmd, Ctrl | Ctrl |
| Right Cmd | Super |
| Option | Alt |

## Maintenance

- **After changing `config.toml`:** restart Edgehop with the command in step 8.
- **After changing the code:** run `deploy/install-mac.sh` again. For Linux, repeat steps 3 to 5.
- **Log:** `~/Library/Logs/edgehop.log`.
- **Run it by hand:** `target/release/edgehop control`. Only one copy can run at a time.
- **Uninstall:** `deploy/uninstall-mac.sh` on the Mac. On Linux, `sudo ~/edgehop/uninstall-agent.sh` and
  `~/edgehop/uninstall-clipboard.sh`.

To measure the connection, stop Edgehop first, because it would take the connection back:

```sh
launchctl bootout gui/$(id -u)/com.sangnguyen.edgehop
target/release/edgehop check <linux-ip>:24820 --seconds 8
deploy/install-mac.sh   # starts Edgehop again
```

The check moves the Linux pointer in a circle, 125 times a second, then reports the delay and the number of visible hitches.

## Security

- The connection uses Noise `NNpsk0`. Both machines must hold the same key, all data is encrypted, and a recorded session cannot
  be replayed.
- Anyone who has the key file and can reach port 24820 can type on the Linux machine. Protect the key like a password.
- Anyone who has the key and can reach port 24821 can read and replace the Linux clipboard, including the contents of files that
  are currently copied. The Mac opens no ports.
- Received files are written only to the cache folders named above. Paths and links that lead outside them are refused.
- Contents that a password manager marks as private are not sent. The log records the type and size of what was copied, never the
  contents.
- The agent runs as a temporary systemd user whose only privilege is access to `/dev/uinput`.
- Keystrokes are never logged, except by `agent --dry-run`, which exists for testing.

## Limitations

- Text and images can be up to 32 MB, and text loses its formatting. Files can be up to 1 GB and 50,000 items per copy.
- Cutting a file and pasting it on the other machine makes a copy. The original stays where it was.
- Dragging files between machines and multi-finger trackpad gestures are not supported.
- The volume and brightness keys always control the Mac.
- While a password field is active on the Mac, macOS does not let other programs read the keyboard, so keys keep going to the Mac.
- The Mac pointer stays visible at the edge of the screen instead of disappearing.
- The pointer uses absolute positions, so games that need relative mouse movement do not work well.

## Code layout

| File | Purpose |
|---|---|
| `src/controller.rs` | Decides which machine gets each event (pure logic, tested) |
| `src/capture_macos.rs` | Captures input on the Mac with an event tap |
| `src/link.rs`, `src/secure.rs`, `src/proto.rs` | Reconnection, encryption and message format |
| `src/agent.rs`, `src/inject_linux.rs` | Receive events and replay them through uinput |
| `src/clipboard.rs` | Transfers copied contents over a separate port |
| `src/files.rs` | Packs and unpacks copied files |
| `src/clipboard_macos.rs`, `src/clipboard_linux.rs` | Read and write each machine's clipboard |
| `src/keymap.rs` | Translates key codes |
| `src/instance.rs` | Prevents two copies of `control` from running at once |
| `deploy/macos/` | `Info.plist` and LaunchAgent for the Mac app |

Run the tests with `cargo test`.

## License

[MIT](LICENSE). You are free to use, change and share this project as long as you keep the copyright notice.

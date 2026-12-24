# edgehop

Tiếng Việt | [English](README.en.md)

Dùng chung bàn phím và chuột của máy Mac với một máy Linux qua mạng, tương tự Universal Control.
Rê chuột qua mép màn hình Mac thì chuột và bàn phím chuyển sang Linux.

![Con trỏ đi từ màn hình Mac sang Ubuntu, gõ chữ, rồi copy văn bản và file giữa hai máy](docs/demo.gif)

*Hoạt hình minh họa, không phải quay màn hình thật.*

## Dùng hằng ngày

Cài một lần để chương trình tự chạy mỗi khi đăng nhập vào Mac:

```sh
deploy/install-mac.sh
```

Lần đầu, vào System Settings > Privacy & Security > **System & App Protection Override** và cho phép **Edgehop** điều khiển
toàn bộ máy Mac và mọi app. Chỉ chọn vài app thì không đủ. Trước macOS 27.3, mục này tên là Accessibility.
Cấp quyền xong thì khởi động lại Edgehop bằng lệnh `launchctl kickstart` bên dưới để nó nhận quyền.
Chạy lại script này sau khi sửa code.
Đổi `config.toml` xong cũng cần khởi động lại: `launchctl kickstart -k gui/$(id -u)/com.sangnguyen.edgehop`.
Log nằm ở `~/Library/Logs/edgehop.log`. Gỡ: `deploy/uninstall-mac.sh`.

Muốn chạy tay thì dùng `target/release/edgehop control`. Mỗi lúc chỉ một bản được chạy.

- **Chuyển máy:** đẩy chuột vào mép màn hình (mặc định bên phải), hoặc bấm `Ctrl+Option+Cmd+Space`.
- **Quay về Mac:** đẩy chuột ngược lại mép đó, hoặc bấm lại tổ hợp trên.
- **Copy qua lại:** copy văn bản, ảnh, file hoặc thư mục ở một máy, chuyển sang máy kia rồi dán. Clipboard được chuyển đúng lúc đổi máy, và
  chỉ khi có nội dung mới. Terminal trên Linux dán bằng `Cmd+Shift+V`, các app khác dùng `Cmd+V`.
- **Copy file:** file được gửi ngay khi chuyển máy, và chỉ dán được sau khi gửi xong. Lần đầu copy file trong Desktop, Documents
  hoặc Downloads, macOS hỏi quyền cho Edgehop. Bản nhận được nằm trong `~/.cache/edgehop` (Linux) hoặc
  `~/Library/Caches/com.sangnguyen.edgehop` (Mac), mỗi máy giữ 3 lần gần nhất.
- **Mất mạng:** quá 3 giây không có phản hồi, Mac tự lấy lại bàn phím và chuột.

| Phím trên Mac | Trên Linux |
|---|---|
| Cmd trái, Ctrl | Ctrl |
| Cmd phải | Super |
| Option | Alt |

## Cài đặt

1. Trên Mac: `cargo build --release`, rồi `target/release/edgehop keygen` để tạo khóa chung.
2. Tạo `~/.config/edgehop/config.toml`:

   ```toml
   agent = "<ip-của-linux>:24820"
   side = "right"          # left, right, top, bottom
   pointer_speed = 1.0
   scroll_speed = 1.0
   edge_resistance = 40    # tăng nếu hay chuyển nhầm máy
   ```
3. Chép agent sang Linux (cần `rustup target add x86_64-unknown-linux-musl`): `deploy/push-agent.sh <ssh-host>`.
4. Trên Linux: `sudo ~/edgehop/install-agent.sh <ip-của-linux>:24820`.
5. Trên Linux, để chia sẻ clipboard: `~/edgehop/install-clipboard.sh <ip-của-linux>:24821`. Chạy không có sudo, bằng user đang đăng
   nhập màn hình; cần gói `xclip`. Cổng luôn là cổng của agent cộng 1. Muốn tắt thì đặt `clipboard = false` trong `config.toml`.
6. Trên Mac: chạy `deploy/install-mac.sh` và cấp quyền cho Edgehop như trên.

Kiểm tra kết nối và độ trễ: `target/release/edgehop check <ip>:24820 --seconds 8`. Lệnh này di chuyển chuột trên máy Linux
theo vòng tròn 125 lần mỗi giây rồi báo độ trễ và số lần khựng. Edgehop đang chạy sẽ giành lại kết nối, nên tắt nó trước bằng
`launchctl bootout gui/$(id -u)/com.sangnguyen.edgehop`, xong thì bật lại bằng `deploy/install-mac.sh`.
Gỡ agent: `sudo ~/edgehop/uninstall-agent.sh`. Gỡ phần clipboard: `~/edgehop/uninstall-clipboard.sh`.

## Bảo mật

- Kết nối dùng Noise `NNpsk0`: cả hai máy phải có cùng khóa, dữ liệu được mã hóa, phiên cũ không phát lại được.
- Ai có file khóa và vào được cổng 24820 thì gõ phím được trên máy Linux. Giữ khóa như mật khẩu.
- Ai có khóa và vào được cổng 24821 thì đọc và thay được clipboard trên Linux, kể cả nội dung các
  file đang được copy. Mac không mở cổng nào.
- File nhận được chỉ được ghi trong thư mục tạm nói trên. Đường dẫn hoặc liên kết trỏ ra ngoài bị từ chối.
- Nội dung mà trình quản lý mật khẩu đánh dấu riêng tư thì không được gửi. Log chỉ ghi loại và số byte, không ghi nội dung.
- Agent chạy bằng user tạm của systemd, chỉ có quyền với `/dev/uinput`.
- Chương trình không ghi phím vào log, trừ `agent --dry-run` dùng để thử.

## Giới hạn

- Văn bản và ảnh tối đa 32 MB, văn bản mất định dạng. File tối đa 1 GB và 50.000 mục mỗi lần.
- "Cut" rồi dán sang máy kia chỉ tạo bản sao, file gốc vẫn còn.
- Chưa có kéo thả file và cử chỉ trackpad nhiều ngón.
- Phím âm lượng và độ sáng vẫn thuộc về Mac.
- Khi một ô mật khẩu trên Mac đang được chọn, macOS không cho đọc phím, nên phím vẫn vào Mac.
- Con trỏ Mac đứng yên ở mép màn hình chứ không ẩn đi.
- Chuột dùng tọa độ tuyệt đối, nên không hợp với game cần chuyển động tương đối.

## Cấu trúc

| File | Việc |
|---|---|
| `src/controller.rs` | Quyết định sự kiện thuộc máy nào (logic thuần, có test) |
| `src/capture_macos.rs` | Bắt sự kiện trên Mac bằng event tap |
| `src/link.rs`, `src/secure.rs`, `src/proto.rs` | Kết nối lại, mã hóa, định dạng gói tin |
| `src/agent.rs`, `src/inject_linux.rs` | Nhận và phát lại sự kiện qua uinput |
| `src/clipboard.rs` | Chuyển nội dung đã copy qua cổng riêng |
| `src/files.rs` | Đóng gói và mở gói file được copy |
| `src/clipboard_macos.rs`, `src/clipboard_linux.rs` | Đọc và ghi clipboard của từng máy |
| `src/keymap.rs` | Bảng đổi mã phím |
| `src/instance.rs` | Không cho chạy hai bản `control` cùng lúc |
| `deploy/macos/` | `Info.plist` và LaunchAgent cho bản tự chạy trên Mac |

Test: `cargo test`.

## Giấy phép

[MIT](LICENSE). Bạn được tự do dùng, sửa và chia sẻ lại, miễn là giữ thông báo bản quyền.

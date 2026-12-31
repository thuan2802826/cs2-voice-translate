# CS2 Voice Translate

Dịch giọng CS2 theo thời gian thực bằng Rust: mic của bạn và giọng đồng đội trong game hiện phụ đề tiếng Việt, tiếng Anh, tiếng Trung kèm pinyin trên overlay trong suốt.

App Rust nhẹ cho Windows, overlay cửa sổ nổi trong suốt xuyên chuột, không chèn thư viện vào tiến trình CS2. Chạy CS2 ở Fullscreen Windowed để overlay hiện trên game.

## Cách dùng

1. Lấy API key Gemini miễn phí ở Google AI Studio, tạo `key.txt` cạnh exe và dán key vào. Không chia sẻ key.
2. Để `config.txt` cạnh exe, sửa các mục cần thiết.
3. Chạy exe. App ghi `cs2-live-translate.log` cạnh exe để debug, log không chứa API key.

## Trạng thái

- Mic: hiện nguyên văn tiếng Việt, bản dịch Anh, Trung + pinyin.
- Giọng game qua loopback: đồng đội nói ngôn ngữ nào cũng dịch Việt/Anh/Trung + pinyin, tắt bằng `game_voice=0` trong `config.txt`.
- Lõi tách người nói `src/speaker.rs` tối đa 4 đồng đội đã có unit test. Model ReDimNet2-B1 (MIT, PalabraAI) để file riêng cạnh exe, chưa nối vào bản build này và chưa quét HUD màu.
- Chưa test trên máy Windows/CS2/API key thật.

## Build

```powershell
cargo build --release
```

Repo này mặc định bật feature `voice`. Bật cả hai phần bằng `cargo build --release --features voice,chat`.

## Giấy phép

MIT. Gemini là dịch vụ của Google, người dùng tự cấp API key và tuân thủ điều khoản của Google.

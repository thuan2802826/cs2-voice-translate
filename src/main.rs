#![windows_subsystem = "windows"]
use base64::{engine::general_purpose::STANDARD, Engine};
use cs2_live_translate::chat::{
    default_steam_roots, display_line, find_console_log, is_radio_phrase, needs_translation,
    parse_config,
    parse_line, say_cfg_content, ChatConfig, LogTail, QuickTarget, Translator,
};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use futures_util::{SinkExt, StreamExt};
use pinyin::ToPinyin;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::Message;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Một tin chat trong khung dịch riêng kiểu CS2-Echo:
/// dòng trên [ALL] Tên: nguyên văn (xám), dòng dưới bản dịch (trắng).
#[derive(Default, Clone)]
struct ChatFeedItem {
    channel: String,
    name: String,
    original: String,
    translated: String,
}

#[derive(Default, Clone)]
struct Lines {
    vi: String,
    en: String,
    zh: String,
    status: String,
    chat: Vec<String>,
    feed: Vec<ChatFeedItem>,
    chat_status: String,
    // Giọng trong game (đồng đội) dịch sang 3 dòng.
    source: String,
    pending_source: String,
    game_source: String,
    game_vi: String,
    game_en: String,
    game_zh: String,
}
static LINES: Mutex<Option<Arc<Mutex<Lines>>>> = Mutex::new(None);

pub fn log(msg: &str) {
    use std::io::Write;
    let path = std::env::current_exe().map(|e| e.with_file_name("cs2-live-translate.log")).unwrap_or_else(|_| "cs2-live-translate.log".into());
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        // Giờ Việt Nam (UTC+7, không đổi giờ mùa) từ epoch.
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() + 7 * 3600)
            .unwrap_or(0);
        let t = format!(
            "{:02}:{:02}:{:02}",
            (secs / 3600) % 24,
            (secs / 60) % 60,
            secs % 60
        );
        let _ = writeln!(f, "[{t}] {msg}");
    }
}
fn push(dst: &mut String, text: &str) {
    // Câu cũ kết thúc rồi thì xóa, chỉ giữ câu đang nói.
    let prev_done = dst.trim_end().ends_with(['.', '!', '?', '。', '？', '！']);
    if prev_done && !text.trim().is_empty() {
        dst.clear();
    }
    dst.push_str(text);
    if dst.chars().count() > 180 {
        let cut: String = dst.chars().skip(dst.chars().count() - 150).collect();
        *dst = cut;
    }
}
fn pinyin_of(zh: &str) -> String {
    zh.chars().map(|c| match c.to_pinyin() {
        Some(p) => format!("{} ", p.with_tone()),
        None => c.to_string(),
    }).collect::<String>().trim().to_string()
}

/// Ghi log cạnh exe để anh gửi Arya debug. Tuyệt đối không ghi API key.
fn app_log(msg: &str) {
    use std::io::Write;
    static LOCK: Mutex<()> = Mutex::new(());
    let _g = LOCK.lock().unwrap();
    if let Ok(exe) = std::env::current_exe() {
        let path = exe.with_file_name("cs2-live-translate.log");
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let _ = writeln!(f, "[{secs}] {msg}");
        }
    }
}

fn steam_path_from_registry() -> Option<std::path::PathBuf> {
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
        REG_VALUE_TYPE,
    };
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(wide(r"Software\Valve\Steam").as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return None;
        }
        let mut buf = vec![0u16; 512];
        let mut len = (buf.len() * 2) as u32;
        let mut ty = REG_VALUE_TYPE::default();
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(wide("SteamPath").as_ptr()),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if !ok {
            return None;
        }
        let n = (len as usize / 2).min(buf.len());
        let s = String::from_utf16_lossy(&buf[..n])
            .trim_end_matches('\0')
            .replace('/', "\\");
        if s.is_empty() { None } else { Some(std::path::PathBuf::from(s)) }
    }
}

/// Luồng dịch chat: tail console.log (-condebug), không chạm vào tiến trình CS2.
fn start_chat(lines: Arc<Mutex<Lines>>, key: String, cfg: ChatConfig) {
    std::thread::spawn(move || {
        let mut roots = default_steam_roots();
        if let Some(p) = steam_path_from_registry() {
            roots.insert(0, p);
        }
        let mut translator =
            Translator::new(key.clone(), cfg.gemini_model.clone(), cfg.target_lang.clone());
        loop {
            let Some(path) = find_console_log(&cfg, &roots) else {
                app_log("chat: chua thay console.log (can -condebug + mo CS2)");
                lines.lock().unwrap().chat_status =
                    "Chat: chưa thấy console.log — thêm -condebug vào Launch Options của CS2, mở game rồi chờ".into();
                std::thread::sleep(std::time::Duration::from_secs(5));
                continue;
            };
            app_log(&format!("chat: doc console.log tai {}", path.display()));
            if let Some(dir) = path.parent() {
                *CS2_CFG_DIR.lock().unwrap() = Some(dir.join("cfg"));
            }
            let Ok(mut tail) = LogTail::open_at_end(&path) else {
                std::thread::sleep(std::time::Duration::from_secs(2));
                continue;
            };
            lines.lock().unwrap().chat_status = if key.is_empty() {
                "Chat: đang đọc console.log, chưa có key nên hiện nguyên văn".into()
            } else {
                "Chat: đang chờ tin nhắn trong game...".into()
            };
            loop {
                match tail.poll() {
                    Ok(new_lines) => {
                        for line in &new_lines {
                            let Some(msg) = parse_line(line) else { continue };
                            if !cfg.own_name.is_empty()
                                && msg.name.eq_ignore_ascii_case(&cfg.own_name)
                            {
                                continue;
                            }
                            // Radio nhân vật (cheer/negative/ném bom): bỏ qua
                            // hẳn, không hiện khung, không tốn token dịch.
                            if is_radio_phrase(&msg.message) {
                                continue;
                            }
                            app_log(&format!("chat: [{}] {}: {}", msg.channel, msg.name, msg.message));
                            let original = display_line(&msg, None);
                            {
                                let mut l = lines.lock().unwrap();
                                l.chat.push(original.clone());
                                while l.chat.len() > cfg.chat_lines {
                                    l.chat.remove(0);
                                }
                                l.feed.push(ChatFeedItem {
                                    channel: msg.channel.clone(),
                                    name: msg.name.clone(),
                                    original: msg.message.clone(),
                                    translated: String::new(),
                                });
                                while l.feed.len() > cfg.chat_lines {
                                    l.feed.remove(0);
                                }
                                mark_chat_activity();
                            }
                            if needs_translation(&msg.message) && !key.is_empty() {
                                match translator.translate(&msg.message) {
                                    Ok(t) => {
                                        app_log(&format!("chat dich: {t}"));
                                        let done = display_line(&msg, Some(&t));
                                        let mut l = lines.lock().unwrap();
                                        if let Some(slot) =
                                            l.chat.iter_mut().rev().find(|s| **s == original)
                                        {
                                            *slot = done;
                                        }
                                        if let Some(item) = l.feed.iter_mut().rev().find(|i| {
                                            i.name == msg.name && i.original == msg.message
                                        }) {
                                            item.translated = t;
                                        }
                                    }
                                    Err(e) => {
                                        app_log(&format!("chat loi dich: {e}"));
                                        lines.lock().unwrap().chat_status =
                                            format!("Chat: lỗi dịch ({e})");
                                    }
                                }
                            }
                        }
                    }
                    Err(_) => break, // file biến mất/đổi: tìm lại từ đầu
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        }
    });
}

/// Gom mảnh phụ đề thành câu rồi mới ghi log, tránh log vụn từng chữ.
fn log_sentence(buf: &mut String, label: &str, chunk: &str) {
    buf.push_str(chunk);
    let done = chunk.trim_end().ends_with(['.', '!', '?', '。', '？', '！'])
        || buf.chars().count() > 140;
    if done && !buf.trim().is_empty() {
        log(&format!("{label}: {}", buf.trim()));
        buf.clear();
    }
}

async fn session(key: String, model: String, target: &'static str, mut rx: broadcast::Receiver<Vec<u8>>, lines: Arc<Mutex<Lines>>, kind: &'static str) {
    let url = format!("wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent?key={key}");
    let mut in_buf = String::new();
    let mut out_buf = String::new();
    loop {
        match tokio_tungstenite::connect_async(&url).await {
            Ok((ws, _)) => {
                let (mut write, mut read) = ws.split();
                let setup = serde_json::json!({"setup":{
                    "model":format!("models/{model}"),
                    "generationConfig":{"responseModalities":["AUDIO"],
                        "translationConfig":{"targetLanguageCode":target,"echoTargetLanguage":true}},
                    "inputAudioTranscription":{}, "outputAudioTranscription":{}
                }}).to_string();
                if write.send(Message::Text(setup.into())).await.is_err() { continue; }
                log(&format!("session {kind} {target} connected"));
                if kind == "mic-en" { lines.lock().unwrap().status = "Đang nghe... nói tiếng Việt đi anh".into(); }
                loop {
                    tokio::select! {
                        chunk = rx.recv() => {
                            match chunk {
                                Ok(pcm) => {
                                    let msg = serde_json::json!({"realtimeInput":{"audio":{
                                        "data": STANDARD.encode(&pcm), "mimeType":"audio/pcm;rate=16000"}}}).to_string();
                                    if write.send(Message::Text(msg.into())).await.is_err() { break; }
                                }
                                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                                Err(_) => return,
                            }
                        }
                        msg = read.next() => {
                            let msg = match msg {
                                Some(Ok(m)) => m,
                                Some(Err(e)) => { log(&format!("session {kind} {target} read error: {e}")); break; }
                                None => { log(&format!("session {kind} {target} closed by server")); break; }
                            };
                            let text = match msg {
                                Message::Text(t) => t.to_string(),
                                Message::Binary(b) => String::from_utf8_lossy(&b).into_owned(),
                                Message::Close(c) => {
                                    log(&format!("session {kind} {target} close: {c:?}"));
                                    let close_dbg = format!("{c:?}");
                                    if close_dbg.contains("API key not valid") {
                                        lines.lock().unwrap().status =
                                            "API key không đúng: kiểm tra lại key.txt, dán key Gemini từ AI Studio".into();
                                        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                                    } else if close_dbg.contains("exceeded your current quota") {
                                        lines.lock().unwrap().status =
                                            "Hết hạn mức Gemini free, chờ 1 phút app tự nối lại".into();
                                        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                                    }
                                    break;
                                }
                                _ => continue,
                            };
                            let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
                            if v.get("setupComplete").is_some() {
                                log(&format!("session {kind} {target} setupComplete"));
                            }
                            if let Some(err) = v.get("error") {
                                log(&format!("session {kind} {target} error: {err}"));
                                lines.lock().unwrap().status = format!("Lỗi Gemini: {err}");
                            }
                            if v.get("goAway").is_some() { log(&format!("session {target} goAway, reconnecting")); break; }
                            if let Some(sc) = v.get("serverContent") {
                                let input_t = sc.pointer("/inputTranscription/text").and_then(|x| x.as_str()).map(|s| s.to_string());
                                let output_t = sc.pointer("/outputTranscription/text").and_then(|x| x.as_str()).map(|s| s.to_string());
                                {
                                    let mut l = lines.lock().unwrap();
                                    if kind == "mic-vi" {
                                        // Câu mới: giữ câu gốc cũ hiện tới khi bản dịch câu mới về mới thay.
                                        if let Some(t) = &input_t {
                                            let old_done = l.source.trim_end().ends_with(['.', '!', '?', '。', '？', '！']);
                                            if old_done && !t.trim().is_empty() {
                                                l.pending_source.push_str(t);
                                            } else if !l.pending_source.is_empty() {
                                                l.pending_source.push_str(t);
                                            } else {
                                                push(&mut l.source, t);
                                            }
                                        }
                                        if let Some(t) = &output_t {
                                            if !l.pending_source.is_empty() {
                                                l.source = std::mem::take(&mut l.pending_source);
                                                l.vi.clear(); l.en.clear(); l.zh.clear();
                                            }
                                            push(&mut l.vi, t);
                                        }
                                    }
                                    if kind == "game-vi" {
                                        if let Some(t) = &input_t { push(&mut l.game_source, t); }
                                    }
                                    if let Some(t) = &output_t {
                                        match kind {
                                            "mic-vi" => {}
                                            "mic-en" => push(&mut l.en, t),
                                            "mic-zh" => push(&mut l.zh, t),
                                            "game-vi" => push(&mut l.game_vi, t),
                                            "game-en" => push(&mut l.game_en, t),
                                            _ => push(&mut l.game_zh, t),
                                        }
                                    }
                                }
                                // Lưu log người nói: anh + đồng đội (chưa rõ ai, xem README).
                                if let Some(t) = &input_t {
                                    match kind {
                                        "mic-vi" => log_sentence(&mut in_buf, "anh noi (goc)", t),
                                        "game-vi" => log_sentence(&mut in_buf, "dong doi noi (goc)", t),
                                        _ => {}
                                    }
                                }
                                if let Some(t) = &output_t {
                                    match kind {
                                        "mic-vi" => log_sentence(&mut out_buf, "anh -> VI", t),
                                        "mic-en" => log_sentence(&mut out_buf, "anh -> EN", t),
                                        "mic-zh" => log_sentence(&mut out_buf, "anh -> ZH", t),
                                        "game-vi" => log_sentence(&mut out_buf, "dong doi -> VI", t),
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Err(e) => {
                log(&format!("session {target} connect error: {e}")); lines.lock().unwrap().status = format!("Lỗi kết nối Gemini: {e}");
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        // drain stale audio
        while rx.try_recv().is_ok() {}
    }
}

fn start_mic(tx: broadcast::Sender<Vec<u8>>) -> Result<cpal::Stream, String> {
    start_capture(tx, false)
}

fn find_cs2_pid() -> Option<u32> {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut pid = None;
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let name = String::from_utf16_lossy(
                    &entry.szExeFile[..entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len())],
                );
                if name.eq_ignore_ascii_case("cs2.exe") {
                    pid = Some(entry.th32ProcessID);
                    break;
                }
                if Process32NextW(snap, &mut entry).is_err() { break; }
            }
        }
        let _ = windows::Win32::Foundation::CloseHandle(snap);
        pid
    }
}

/// Tiếng trong game: CHỈ bắt tiếng của riêng tiến trình cs2.exe
/// (WASAPI process loopback), không nghe Discord/Spotify/Chrome hay app nào khác.
/// CS2 chưa mở thì chờ, mở rồi tự bắt; CS2 tắt/mở lại thì tự bắt lại theo PID mới.
fn start_game_audio(tx: broadcast::Sender<Vec<u8>>) {
    std::thread::spawn(move || loop {
        let Some(pid) = find_cs2_pid() else {
            app_log("game audio: chua thay cs2.exe, cho game mo (chi nghe tieng CS2)");
            std::thread::sleep(std::time::Duration::from_secs(3));
            continue;
        };
        app_log(&format!("game audio: bat tieng rieng cs2.exe pid={pid}"));
        if let Err(e) = capture_cs2_audio(pid, &tx) {
            app_log(&format!("game audio loi: {e}"));
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    });
}

fn capture_cs2_audio(pid: u32, tx: &broadcast::Sender<Vec<u8>>) -> Result<(), String> {
    use std::collections::VecDeque;
    wasapi::initialize_mta().ok().map_err(|e| e.to_string())?;
    // Xin thẳng 16kHz mono float, autoconvert của WASAPI tự đổi từ format game.
    let format = wasapi::WaveFormat::new(32, 32, &wasapi::SampleType::Float, 16000, 1, None);
    let blockalign = format.get_blockalign() as usize;
    let mut client = wasapi::AudioClient::new_application_loopback_client(pid, true)
        .map_err(|e| e.to_string())?;
    let mode = wasapi::StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 0 };
    client.initialize_client(&format, &wasapi::Direction::Capture, &mode)
        .map_err(|e| e.to_string())?;
    let event = client.set_get_eventhandle().map_err(|e| e.to_string())?;
    let capture = client.get_audiocaptureclient().map_err(|e| e.to_string())?;
    client.start_stream().map_err(|e| e.to_string())?;
    app_log("game audio: dang nghe rieng CS2");
    let mut queue: VecDeque<u8> = VecDeque::new();
    loop {
        if find_cs2_pid() != Some(pid) {
            let _ = client.stop_stream();
            return Err("cs2.exe da tat/doi pid".into());
        }
        let frames = capture.get_next_packet_size().map_err(|e| e.to_string())?.unwrap_or(0);
        if frames > 0 {
            capture.read_from_device_to_deque(&mut queue).map_err(|e| e.to_string())?;
        }
        // Gom 100ms = 1600 mẫu mono 16k rồi gửi, lọc chunk quá nhỏ.
        while queue.len() >= blockalign * 1600 {
            let mut samples = Vec::with_capacity(1600);
            for _ in 0..1600 {
                let b: Vec<u8> = queue.drain(..blockalign).collect();
                samples.push(f32::from_le_bytes([b[0], b[1], b[2], b[3]]).clamp(-1.0, 1.0));
            }
            emit_pcm(tx, &samples, 0.004);
        }
        if event.wait_for_event(1000).is_err() && frames == 0 {
            continue;
        }
    }
}

fn start_capture(tx: broadcast::Sender<Vec<u8>>, game: bool) -> Result<cpal::Stream, String> {
    let host = cpal::default_host();
    let (device, config) = if game {
        let d = host.default_output_device().ok_or("Không thấy thiết bị phát tiếng game")?;
        let c = d.default_output_config().map_err(|e| e.to_string())?;
        (d, c)
    } else {
        let d = host.default_input_device().ok_or("Không thấy mic")?;
        let c = d.default_input_config().map_err(|e| e.to_string())?;
        (d, c)
    };
    let rate = config.sample_rate().0 as f32;
    let channels = config.channels() as usize;
    // Tiếng game có súng/nhạc nền: bỏ chunk quá nhỏ để đỡ tốn quota + đỡ dịch bậy.
    let gate_rms: f32 = if game { 0.004 } else { 0.0 };
    let mut buf: Vec<f32> = Vec::new();
    let mut pos = 0f32;
    let stream = device.build_input_stream(&config.into(), move |data: &[f32], _| {
        for frame in data.chunks(channels) {
            buf.push(frame.iter().sum::<f32>() / channels as f32);
        }
        // resample to 16k, emit 100ms chunks (1600 samples)
        let step = rate / 16000.0;
        let mut samples: Vec<f32> = Vec::new();
        while (pos as usize) < buf.len() {
            samples.push(buf[pos as usize].clamp(-1.0, 1.0));
            pos += step;
            if samples.len() >= 1600 {
                emit_pcm(&tx, &samples, gate_rms);
                samples.clear();
            }
        }
        let consumed = (pos as usize).min(buf.len());
        buf.drain(..consumed);
        pos -= consumed as f32;
        if !samples.is_empty() { emit_pcm(&tx, &samples, gate_rms); }
    }, |e| eprintln!("audio error: {e}"), None).map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(stream)
}

fn emit_pcm(tx: &broadcast::Sender<Vec<u8>>, samples: &[f32], gate_rms: f32) {
    if gate_rms > 0.0 {
        let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
        if rms < gate_rms {
            return;
        }
    }
    let mut out: Vec<u8> = Vec::with_capacity(samples.len() * 2);
    for s in samples {
        out.extend_from_slice(&((*s * 32767.0) as i16).to_le_bytes());
    }
    let _ = tx.send(out);
}

fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain([0]).collect() }

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let screen_dc = BeginPaint(hwnd, &mut ps);
            let mut rect = RECT::default();
            let _ = GetClientRect(hwnd, &mut rect);
            // Vẽ vào bộ đệm rồi chép một lần, chữ không nháy.
            let hdc = CreateCompatibleDC(screen_dc);
            let bitmap = CreateCompatibleBitmap(screen_dc, rect.right, rect.bottom);
            let old_bitmap = SelectObject(hdc, bitmap);
            let brush = CreateSolidBrush(COLORREF(0x00000000));
            FillRect(hdc, &rect, brush);
            let _ = DeleteObject(brush);
            SetBkMode(hdc, TRANSPARENT);
            let lines = LINES.lock().unwrap().clone();
            let (vi, en, zh, status, chat, chat_status, game_vi, game_en, game_zh, source, game_source) = match lines {
                Some(l) => {
                    let l = l.lock().unwrap();
                    (
                        l.vi.clone(), l.en.clone(), l.zh.clone(), l.status.clone(),
                        l.chat.clone(), l.chat_status.clone(),
                        l.game_vi.clone(), l.game_en.clone(), l.game_zh.clone(), l.source.clone(), l.game_source.clone(),
                    )
                }
                None => Default::default(),
            };
            let py = pinyin_of(&zh);
            let game_py = pinyin_of(&game_zh);
            let game_vi_row = if game_vi.is_empty() { String::new() } else { format!("Đồng đội: {game_vi}") };
            // Dòng mic luôn hiện nguyên văn anh đã nói để kiểm tra nghe nhầm.
            let vi_row = if source.is_empty() { status.clone() } else { format!("Anh nói: {source}") };
            // Chỉ xét câu cuối đang nói, câu cũ khác tiếng không làm chậm nhận diện.
            let src_now = source.rsplit(['.', '!', '?', '。', '？', '！']).next().unwrap_or(&source);
            let src_cjk = src_now.chars().filter(|c| ('\u{4e00}'..='\u{9fff}').contains(c)).count();
            let src_vi = src_now.chars().filter(|c| "ăâđêôơưáàảãạấầẩẫậắằẳẵặéèẻẽẹếềểễệíìỉĩịóòỏõọốồổỗộớờởỡợúùủũụứừửữựýỳỷỹỵĂÂĐÊÔƠƯÁÀẢÃẠẤẦẨẪẬẮẰẲẴẶÉÈẺẼẸẾỀỂỄỆÍÌỈĨỊÓÒỎÕỌỐỒỔỖỘỚỜỞỠỢÚÙỦŨỤỨỪỬỮỰÝỲỶỸỴ".contains(*c)).count();
            // Nói tiếng nào thì dịch 2 tiếng còn lại trong Việt/Anh/Trung.
            let src_words: Vec<String> = src_now.to_lowercase().split(|c: char| !c.is_alphabetic()).filter(|w| !w.is_empty()).map(|w| w.to_string()).collect();
            let vi_words = src_words.iter().filter(|w| ["khong","dung","la","gi","vay","roi","di","nao","the","nay","anh","em","minh","ban","cho","voi","cua","mot","hai","ba","bon","nam","sau","bay","tam","chin","muoi","dau","sao","khi","neu","thi","ma","nha","nhi","day","do","kia","ay","oi","a","u","ok"].contains(&w.as_str())).count();
            let en_words = src_words.iter().filter(|w| ["the","is","are","you","i","we","they","he","she","it","to","go","come","here","there","what","where","when","why","how","yes","no","okay","hello","thanks","please","push","rush","hold","wait","enemy","one","two","three"].contains(&w.as_str())).count();
            let src_lang = if src_cjk > 0 { "zh" } else if src_vi > 0 || vi_words > en_words { "vi" } else { "en" };
            let show_vi = src_lang != "vi";
            let show_en = src_lang != "en";
            let show_zh = src_lang != "zh";
            let empty = String::new();
            let norm = |t: &str| t.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<String>();
            let mic_is_game = {
                let a = norm(&source); let b = norm(&game_source);
                let ahead: String = a.chars().take(24).collect();
                let bhead: String = b.chars().take(24).collect();
                a.chars().count() > 8 && b.chars().count() > 8 && (b.contains(&ahead) || a.contains(&bhead))
            };
            let mic_rows: Vec<(&str, COLORREF, i32)> = if mic_is_game { vec![] } else { vec![
                (&vi_row, COLORREF(0x00C7C7C7), 16),
                (if show_vi { &vi } else { &empty }, COLORREF(0x00FFFFFF), 19),
                (if show_en { &en } else { &empty }, COLORREF(0x00FFFFFF), 19),
                (if show_zh { &zh } else { &empty }, COLORREF(0x00A8E9FF), 19),
                (if show_zh { &py } else { &empty }, COLORREF(0x008FD8FF), 15),
            ] };
            let game_rows: Vec<(&str, COLORREF, i32)> = vec![
                (&game_vi_row, COLORREF(0x0060D8FF), 16),
                (&game_en, COLORREF(0x00E0E0E0), 15),
                (&game_zh, COLORREF(0x00A8E9FF), 15),
                (&game_py, COLORREF(0x008FD8FF), 14),
            ];
            // Chat chữ hiện ở khung riêng kiểu CS2-Echo cạnh vùng chat game,
            // khung này chỉ còn phụ đề giọng.
            let _ = (&chat, &chat_status);
            let mut y = 8;
            for (text, color, size) in mic_rows.into_iter().chain(
                std::iter::once(("", COLORREF(0), 8)).chain(game_rows.into_iter())
            ) {
                if text.is_empty() { continue; }
                let font = CreateFontW(-size, 0, 0, 0, 700, 0, 0, 0, 1, 0, 0, 5, 0, PCWSTR(wide("Segoe UI").as_ptr()));
                let old = SelectObject(hdc, font);
                SetTextColor(hdc, COLORREF(0x00202020));
                let mut rs = RECT { left: 15, top: y + 1, right: rect.right - 13, bottom: y + size * 3 + 1 };
                let mut ts = wide(text);
                let _ = DrawTextW(hdc, &mut ts, &mut rs, DT_WORDBREAK | DT_LEFT);
                SetTextColor(hdc, color);
                let mut r = RECT { left: 14, top: y, right: rect.right - 14, bottom: y + size * 3 };
                let mut t = wide(text);
                let h = DrawTextW(hdc, &mut t, &mut r, DT_WORDBREAK | DT_LEFT);
                y += h.max(size + 6) + 4;
                SelectObject(hdc, old);
                let _ = DeleteObject(font);
            }
            let _ = BitBlt(screen_dc, 0, 0, rect.right, rect.bottom, hdc, 0, 0, SRCCOPY);
            SelectObject(hdc, old_bitmap);
            let _ = DeleteObject(bitmap);
            let _ = DeleteDC(hdc);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_TIMER => {
            // Thoát ra desktop là ẩn hẳn, chỉ hiện khi CS2 ở cửa sổ trước.
            let show = foreground_is_cs2();
            let _ = ShowWindow(hwnd, if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
            if show { let _ = InvalidateRect(hwnd, None, false); }
            LRESULT(0)
        }
        WM_HOTKEY => {
            if w.0 as i32 == HOTKEY_QUIT_ID {
                app_log("thoat bang Ctrl+Shift+Q");
                PostQuitMessage(0);
            } else if w.0 as i32 == HOTKEY_ID {
                toggle_quick();
            } else if w.0 as i32 == HOTKEY_CHAT_ID {
                toggle_chat_lock();
            } else if w.0 as i32 == HOTKEY_INPLACE_ID || w.0 as i32 == HOTKEY_INPLACE_F8_ID {
                translate_in_place();
            }
            LRESULT(0)
        }
        WM_DESTROY => { PostQuitMessage(0); LRESULT(0) }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

// ---------- Khung dịch chat riêng kiểu CS2-Echo, viết lại bằng Rust ----------
// Echo (.NET/WPF + SQLite) nặng; bản này chỉ một cửa sổ GDI vẽ chữ, không
// thư viện giao diện, không cơ sở dữ liệu. Ctrl+Shift+O khóa/mở khóa:
// khóa = trong suốt + chuột bấm xuyên qua, mở = kéo đặt vị trí như Echo.

static CHAT_HWND: Mutex<isize> = Mutex::new(0);
static CHAT_LOCKED: Mutex<bool> = Mutex::new(true);
static CHAT_FONT: Mutex<i32> = Mutex::new(19);
static CHAT_ALPHA: Mutex<u8> = Mutex::new(165);
const HOTKEY_CHAT_ID: i32 = 2;
const HOTKEY_QUIT_ID: i32 = 9;
const HOTKEY_INPLACE_ID: i32 = 3;
const HOTKEY_INPLACE_F8_ID: i32 = 4;
/// Nhớ bản dịch câu đã dịch tại chỗ, câu lặp lại hiện ngay không chờ mạng.
static INPLACE_CACHE: Mutex<Option<std::collections::HashMap<String, String>>> = Mutex::new(None);
/// Ô chat CS2 có đang mở không, theo dõi qua phím mở chat/Enter/Esc.
/// Phím dịch một nút chỉ ăn khi ô chat đang mở, lúc chơi game bấm nhầm
/// phím đó cũng không làm gì, không đè phím của game.
static CS2_CHAT_OPEN: Mutex<bool> = Mutex::new(false);
static INPLACE_VK: Mutex<u32> = Mutex::new(0x78); // F9
static CHAT_OPEN_KEYS: Mutex<(u32, u32)> = Mutex::new((0x59, 0x55)); // y, u
/// Lần cuối có tin chat mới, để khung chat chỉ hiện khi đang nhắn/xem tin.
static LAST_CHAT_ACTIVITY: Mutex<Option<std::time::Instant>> = Mutex::new(None);
fn mark_chat_activity() {
    *LAST_CHAT_ACTIVITY.lock().unwrap() = Some(std::time::Instant::now());
}

fn draw_shadow_text(hdc: HDC, text: &str, left: i32, top: i32, right: i32, size: i32, color: COLORREF, weight: i32) -> i32 {
    unsafe {
        let font = CreateFontW(-size, 0, 0, 0, weight, 0, 0, 0, 1, 0, 0, 5, 0, PCWSTR(wide("Segoe UI").as_ptr()));
        let old = SelectObject(hdc, font);
        // Bóng đen lệch 1px như Echo, chữ đọc được trên nền game sáng.
        SetTextColor(hdc, COLORREF(0x00000000));
        let mut r = RECT { left: left + 1, top: top + 1, right: right + 1, bottom: top + size * 4 };
        let mut t = wide(text);
        let h = DrawTextW(hdc, &mut t, &mut r, DT_WORDBREAK | DT_LEFT);
        SetTextColor(hdc, color);
        let mut r = RECT { left, top, right, bottom: top + size * 4 };
        let mut t = wide(text);
        DrawTextW(hdc, &mut t, &mut r, DT_WORDBREAK | DT_LEFT);
        SelectObject(hdc, old);
        let _ = DeleteObject(font);
        h.max(size + 4)
    }
}

unsafe extern "system" fn chat_wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rect = RECT::default();
            let _ = GetClientRect(hwnd, &mut rect);
            let brush = CreateSolidBrush(COLORREF(0x000A0A0A));
            FillRect(hdc, &rect, brush);
            let _ = DeleteObject(brush);
            SetBkMode(hdc, TRANSPARENT);
            let locked = *CHAT_LOCKED.lock().unwrap();
            let font_size = *CHAT_FONT.lock().unwrap();
            let (feed, status) = match LINES.lock().unwrap().clone() {
                Some(lines) => {
                    let l = lines.lock().unwrap();
                    (l.feed.clone(), l.chat_status.clone())
                }
                None => Default::default(),
            };
            let mut y = 8;
            // Thanh trạng thái chỉ hiện khi ô chat CS2 đang mở.
            if *CS2_CHAT_OPEN.lock().unwrap() {
            let lang_label = QUICK
                .lock()
                .unwrap()
                .as_ref()
                .map(|q| q.target.label().to_string())
                .unwrap_or_else(|| "English".into());
            y += draw_shadow_text(
                hdc,
                &format!("F9 dịch → {lang_label}   ·   F10 đổi ngôn ngữ"),
                12, y, rect.right - 12, 15, COLORREF(0x0040B2FF), 700,
            ) + 6;
            }
            if !locked {
                y += draw_shadow_text(hdc, "Khung chat: kéo để đặt vị trí — Ctrl+Shift+O để khóa", 12, y, rect.right - 12, 15, COLORREF(0x0040B2FF), 700) + 6;
            }
            if feed.is_empty() {
                if !status.is_empty() {
                    draw_shadow_text(hdc, &status, 12, y, rect.right - 12, 16, COLORREF(0x009A9A9A), 400);
                }
            } else {
                // Tin mới nhất ở dưới cùng như chat game; vẽ từ dưới lên,
                // hết chỗ thì bỏ tin cũ nhất.
                let mut bottom = rect.bottom - 8;
                for item in feed.iter().rev() {
                    let head = format!("[{}] {}: {}", item.channel, item.name, item.original);
                    let body = if item.translated.is_empty() { item.original.as_str() } else { item.translated.as_str() };
                    // Đo chiều cao trước bằng DT_CALCRECT qua vẽ thử ngoài khung.
                    let head_h = draw_shadow_text(hdc, &head, -10000, -10000, -10000 + (rect.right - 24), 15, COLORREF(0), 600);
                    let body_h = draw_shadow_text(hdc, body, -10000, -10000, -10000 + (rect.right - 24), font_size, COLORREF(0), 600);
                    let total = head_h + body_h + 10;
                    if bottom - total < y {
                        break;
                    }
                    bottom -= total;
                    let hy = bottom;
                    draw_shadow_text(hdc, &head, 12, hy, rect.right - 12, 15, COLORREF(0x00AAAAAA), 600);
                    draw_shadow_text(hdc, body, 12, hy + head_h + 1, rect.right - 12, font_size, COLORREF(0x00FFFFFF), 600);
                }
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_TIMER => {
            // Khung chat chỉ hiện khi đang mở ô chat, vừa có tin mới
            // (8 giây để đọc), hoặc đang mở khóa kéo vị trí.
            let recent = LAST_CHAT_ACTIVITY
                .lock()
                .unwrap()
                .map(|t| t.elapsed() < std::time::Duration::from_secs(8))
                .unwrap_or(false);
            let show = !*CHAT_LOCKED.lock().unwrap()
                || (foreground_is_cs2()
                    && (*CS2_CHAT_OPEN.lock().unwrap() || recent));
            unsafe {
                let _ = ShowWindow(hwnd, if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
                if show {
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if !*CHAT_LOCKED.lock().unwrap() {
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
                SendMessageW(hwnd, WM_NCLBUTTONDOWN, WPARAM(HTCAPTION as usize), l);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

fn toggle_chat_lock() {
    let hwnd = HWND(*CHAT_HWND.lock().unwrap() as *mut _);
    if hwnd.0.is_null() {
        return;
    }
    let locked = {
        let mut g = CHAT_LOCKED.lock().unwrap();
        *g = !*g;
        *g
    };
    unsafe {
        let base = WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TOOLWINDOW;
        let ex = if locked {
            base | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE
        } else {
            base
        };
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex.0 as isize);
        let alpha = if locked { *CHAT_ALPHA.lock().unwrap() } else { 245 };
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
        let _ = InvalidateRect(hwnd, None, true);
    }
    app_log(if locked { "khung chat: da khoa (Ctrl+Shift+O mo khoa keo vi tri)" } else { "khung chat: mo khoa, keo de dat vi tri" });
}

// ---------- Gõ nhanh: tiếng Việt -> Anh/Trung để gửi chat ----------
// Ctrl+Shift+T mở ô gõ, Tab đổi Anh/Trung, F2 đổi All/Team,
// Enter dịch + copy (hoặc ghi message.cfg), Esc đóng.

struct Quick {
    input: String,
    target: QuickTarget,
    team: bool,
    status: String,
    busy: bool,
    hwnd: isize,
}
static QUICK: Mutex<Option<Quick>> = Mutex::new(None);
static QUICK_CFG: Mutex<Option<(String, String, String, char, char)>> = Mutex::new(None); // key, model, send_mode, phím chat all/team
static CS2_CFG_DIR: Mutex<Option<std::path::PathBuf>> = Mutex::new(None);
const HOTKEY_ID: i32 = 1;

fn clipboard_set(text: &str) -> bool {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    unsafe {
        if OpenClipboard(None).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let wide_text = wide(text);
        let bytes = wide_text.len() * 2;
        let ok = match GlobalAlloc(GMEM_MOVEABLE, bytes) {
            Ok(hmem) => {
                let ptr = GlobalLock(hmem) as *mut u16;
                if ptr.is_null() {
                    false
                } else {
                    std::ptr::copy_nonoverlapping(wide_text.as_ptr(), ptr, wide_text.len());
                    let _ = GlobalUnlock(hmem);
                    SetClipboardData(13, HANDLE(hmem.0)).is_ok() // 13 = CF_UNICODETEXT
                }
            }
            Err(_) => false,
        };
        let _ = CloseClipboard();
        ok
    }
}

fn clipboard_get() -> Option<String> {
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    unsafe {
        if OpenClipboard(None).is_err() {
            return None;
        }
        let out = GetClipboardData(13).ok().and_then(|h| {
            let ptr = GlobalLock(windows::Win32::Foundation::HGLOBAL(h.0)) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while *ptr.add(len) != 0 && len < 4096 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
            let _ = GlobalUnlock(windows::Win32::Foundation::HGLOBAL(h.0));
            Some(s)
        });
        let _ = CloseClipboard();
        out
    }
}

fn send_key(vk: u16) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
        VIRTUAL_KEY,
    };
    let mk = |flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [mk(KEYBD_EVENT_FLAGS(0)), mk(KEYEVENTF_KEYUP)];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn send_ctrl_v() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
        VIRTUAL_KEY,
    };
    let mk = |vk: u16, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    // Ctrl xuống, V xuống/lên, Ctrl lên.
    let inputs = [mk(0x11, false), mk(0x56, false), mk(0x56, true), mk(0x11, true)];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn send_ctrl_key(vk: u16) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
        VIRTUAL_KEY,
    };
    let mk = |code: u16, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(code),
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [mk(0x11, false), mk(vk, false), mk(vk, true), mk(0x11, true)];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn foreground_is_cs2() -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        let mut buf = [0u16; 64];
        let n = GetWindowTextW(fg, &mut buf);
        n > 0 && String::from_utf16_lossy(&buf[..n as usize]) == "Counter-Strike 2"
    }
}

/// Móc phím toàn cục chỉ để biết ô chat CS2 đang mở hay đóng và bắt phím
/// dịch một nút. Ngoài CS2, hoặc ô chat đang đóng, phím đi qua bình thường
/// như app không tồn tại. Không chèn gì vào tiến trình game.
unsafe extern "system" fn keyboard_hook(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, KBDLLHOOKSTRUCT, WM_KEYDOWN, WM_SYSKEYDOWN,
    };
    if code >= 0 && (w.0 as u32 == WM_KEYDOWN || w.0 as u32 == WM_SYSKEYDOWN) {
        let kb = &*(l.0 as *const KBDLLHOOKSTRUCT);
        // Bỏ qua phím giả lập do chính app gửi (Ctrl+A/C/V...).
        if kb.flags.0 & 0x10 == 0 && foreground_is_cs2() {
            let vk = kb.vkCode;
            let (key_all, key_team) = *CHAT_OPEN_KEYS.lock().unwrap();
            let mut open = CS2_CHAT_OPEN.lock().unwrap();
            if !*open && (vk == key_all || vk == key_team) {
                *open = true;
            } else if *open && (vk == 0x0D || vk == 0x1B) {
                *open = false; // Enter gửi / Esc đóng ô chat
            } else if *open && vk == *INPLACE_VK.lock().unwrap() {
                drop(open);
                translate_in_place();
                return LRESULT(1); // nuốt phím dịch, game không nhận
            } else if vk == 0x79 {
                // F10: đổi nhanh ngôn ngữ dịch khi nhập Anh <-> Trung.
                drop(open);
                toggle_inplace_lang();
                return LRESULT(1);
            }
        }
    }
    CallNextHookEx(None, code, w, l)
}

fn toggle_inplace_lang() {
    let label = {
        let mut guard = QUICK.lock().unwrap();
        match guard.as_mut() {
            Some(q) => {
                q.target = q.target.next();
                q.target.label().to_string()
            }
            None => return,
        }
    };
    app_log(&format!("dich tai cho: doi ngon ngu sang {label} (F10)"));
    if let Some(lines) = LINES.lock().unwrap().clone() {
        let mut l = lines.lock().unwrap();
        l.feed.push(ChatFeedItem {
            channel: "Ngôn ngữ".into(),
            name: "F10".into(),
            original: "Dịch khi nhập sang".into(),
            translated: label,
        });
        while l.feed.len() > 10 {
            l.feed.remove(0);
        }
    }
}

/// Dịch ngay khi nhập, kiểu Discord: anh gõ tiếng Việt thẳng trong ô chat
/// CS2, bấm Ctrl+Shift+D, chữ trong ô biến thành bản dịch tại chỗ, chưa gửi.
/// Anh xem lại rồi tự bấm Enter. App giả lập Ctrl+A/Ctrl+C để lấy chữ,
/// dịch xong Ctrl+A/Ctrl+V dán đè. Chỉ chạy khi CS2 đang ở cửa sổ trước.
fn translate_in_place() {
    if !*CS2_CHAT_OPEN.lock().unwrap() {
        app_log("dich tai cho: o chat CS2 chua mo, bo qua de khong de phim game");
        return;
    }
    std::thread::spawn(|| {
        let cs2 = unsafe {
            match FindWindowW(None, PCWSTR(wide("Counter-Strike 2").as_ptr())) {
                Ok(h) => h,
                Err(_) => {
                    app_log("dich tai cho: khong thay cua so CS2");
                    return;
                }
            }
        };
        if unsafe { GetForegroundWindow() } != cs2 {
            app_log("dich tai cho: CS2 khong o cua so truoc, bo qua");
            return;
        }
        let saved_clipboard = clipboard_get();
        send_ctrl_key(0x41); // Ctrl+A chọn hết chữ trong ô chat
        std::thread::sleep(std::time::Duration::from_millis(30));
        send_ctrl_key(0x43); // Ctrl+C
        std::thread::sleep(std::time::Duration::from_millis(70));
        let Some(input) = clipboard_get().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
        else {
            app_log("dich tai cho: o chat trong hoac khong copy duoc chu");
            if let Some(old) = saved_clipboard {
                clipboard_set(&old);
            }
            return;
        };
        let (key, model, _mode, _ka, _kt) =
            QUICK_CFG.lock().unwrap().clone().unwrap_or_default();
        let target = QUICK
            .lock()
            .unwrap()
            .as_ref()
            .map(|q| q.target)
            .unwrap_or(QuickTarget::English);
        let cache_key = format!("{}|{input}", target.lang_code());
        let cached = INPLACE_CACHE
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|c| c.get(&cache_key).cloned());
        let result = match cached {
            Some(t) => Ok(t),
            None => {
                let mut translator =
                    Translator::new(key, model, target.lang_code().to_string());
                let r = translator.translate(&input);
                if let Ok(t) = &r {
                    let mut guard = INPLACE_CACHE.lock().unwrap();
                    let cache = guard.get_or_insert_with(Default::default);
                    if cache.len() > 500 {
                        cache.clear();
                    }
                    cache.insert(cache_key, t.clone());
                }
                r
            }
        };
        match result {
            Ok(t) => {
                app_log(&format!("dich tai cho {}: {input} -> {t}", target.lang_code()));
                if unsafe { GetForegroundWindow() } != cs2 {
                    app_log("dich tai cho: CS2 mat cua so truoc khi dan, ban dich giu trong clipboard");
                    clipboard_set(&t);
                    return;
                }
                clipboard_set(&t);
                send_ctrl_key(0x41); // Ctrl+A
                std::thread::sleep(std::time::Duration::from_millis(60));
                send_ctrl_v();
                if let Some(lines) = LINES.lock().unwrap().clone() {
                    let mut l = lines.lock().unwrap();
                    l.feed.push(ChatFeedItem {
                        channel: "Gửi".into(),
                        name: target.label().to_string(),
                        original: input,
                        translated: t,
                    });
                    while l.feed.len() > 10 {
                        l.feed.remove(0);
                    }
                }
            }
            Err(e) => {
                app_log(&format!("dich tai cho loi: {e}"));
                if let Some(old) = saved_clipboard {
                    clipboard_set(&old);
                }
            }
        }
    });
}

/// Gửi thẳng vào chat CS2 kiểu Kysen: chuyển về cửa sổ game, bấm phím mở
/// chat, dán bản dịch, Enter. Chỉ gửi khi đúng cửa sổ CS2 đang ở trước.
fn auto_send_to_cs2(team: bool, key_all: char, key_team: char) -> Result<(), String> {
    unsafe {
        let cs2 = FindWindowW(None, PCWSTR(wide("Counter-Strike 2").as_ptr()))
            .map_err(|_| "không thấy cửa sổ CS2 đang mở".to_string())?;
        if let Some(q) = QUICK.lock().unwrap().as_ref() {
            let _ = ShowWindow(HWND(q.hwnd as *mut _), SW_HIDE);
        }
        std::thread::sleep(std::time::Duration::from_millis(120));
        let _ = SetForegroundWindow(cs2);
        std::thread::sleep(std::time::Duration::from_millis(250));
        if GetForegroundWindow() != cs2 {
            return Err("CS2 chưa ở cửa sổ trước, chưa gửi để tránh gửi nhầm".into());
        }
        let chat_key = if team { key_team } else { key_all };
        send_key(chat_key.to_ascii_uppercase() as u16);
        std::thread::sleep(std::time::Duration::from_millis(300));
        send_ctrl_v();
        std::thread::sleep(std::time::Duration::from_millis(150));
        send_key(0x0D); // Enter
        Ok(())
    }
}

fn quick_submit() {
    let (input, target, team) = {
        let mut q = QUICK.lock().unwrap();
        let Some(q) = q.as_mut() else { return };
        if q.busy || q.input.trim().is_empty() {
            return;
        }
        q.busy = true;
        q.status = "Đang dịch...".into();
        (q.input.trim().to_string(), q.target, q.team)
    };
    std::thread::spawn(move || {
        let (key, model, send_mode, key_all, key_team) =
            QUICK_CFG.lock().unwrap().clone().unwrap_or_default();
        let mut translator = Translator::new(key, model, target.lang_code().to_string());
        let result = translator.translate(&input);
        let mut status = String::new();
        match &result {
            Ok(t) => {
                app_log(&format!("go nhanh {}: {input} -> {t}", target.lang_code()));
                if send_mode == "auto" {
                    clipboard_set(t);
                    match auto_send_to_cs2(team, key_all, key_team) {
                        Ok(()) => status = format!("Đã gửi thẳng vào chat CS2: {t}"),
                        Err(e) => {
                            status =
                                format!("Chưa gửi tự động được ({e}), bản dịch đã copy: {t}")
                        }
                    }
                } else if send_mode == "cfg" {
                    let dir = CS2_CFG_DIR.lock().unwrap().clone();
                    match dir {
                        Some(dir) => {
                            let path = dir.join("message.cfg");
                            match std::fs::write(&path, say_cfg_content(team, t)) {
                                Ok(()) => {
                                    status = format!(
                                        "Đã ghi message.cfg — vào game bấm phím bind exec là gửi: {t}"
                                    )
                                }
                                Err(e) => status = format!("Ghi message.cfg lỗi: {e}"),
                            }
                        }
                        None => {
                            status = "Chưa thấy thư mục CS2 (mở game trước), đã copy thay thế".into();
                            clipboard_set(t);
                        }
                    }
                } else if clipboard_set(t) {
                    status = format!("Đã copy, vào chat CS2 dán Ctrl+V: {t}");
                } else {
                    status = format!("Copy lỗi, bản dịch: {t}");
                }
                if let Some(lines) = LINES.lock().unwrap().clone() {
                    let mut l = lines.lock().unwrap();
                    l.chat.push(format!("[Gửi {}] {}", target.label(), t));
                    while l.chat.len() > 6 {
                        l.chat.remove(0);
                    }
                    l.feed.push(ChatFeedItem {
                        channel: "Gửi".into(),
                        name: target.label().to_string(),
                        original: input.clone(),
                        translated: t.clone(),
                    });
                    while l.feed.len() > 10 {
                        l.feed.remove(0);
                    }
                }
            }
            Err(e) => {
                app_log(&format!("go nhanh loi dich: {e}"));
                status = format!("Lỗi dịch: {e}");
            }
        }
        if let Some(q) = QUICK.lock().unwrap().as_mut() {
            q.busy = false;
            if result.is_ok() {
                q.input.clear();
            }
            q.status = status;
        }
    });
}

unsafe extern "system" fn quick_wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rect = RECT::default();
            let _ = GetClientRect(hwnd, &mut rect);
            let brush = CreateSolidBrush(COLORREF(0x00181818));
            FillRect(hdc, &rect, brush);
            let _ = DeleteObject(brush);
            SetBkMode(hdc, TRANSPARENT);
            let (input, target, team, status) = match QUICK.lock().unwrap().as_ref() {
                Some(q) => (q.input.clone(), q.target, q.team, q.status.clone()),
                None => (String::new(), QuickTarget::English, false, String::new()),
            };
            let chan = if team { "Team" } else { "All" };
            let rows: [(String, COLORREF, i32); 3] = [
                (
                    format!(
                        "Gõ tiếng Việt → {} [{}]  (Tab: Anh/Trung · F2: All/Team · Enter: dịch · Esc: đóng)",
                        target.label(),
                        chan
                    ),
                    COLORREF(0x009A9A9A),
                    16,
                ),
                (format!("{input}▌"), COLORREF(0x00FFFFFF), 24),
                (status, COLORREF(0x00A8FFB0), 16),
            ];
            let mut y = 8;
            for (text, color, size) in rows {
                if text.is_empty() {
                    continue;
                }
                let font = CreateFontW(-size, 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 5, 0, PCWSTR(wide("Segoe UI").as_ptr()));
                let old = SelectObject(hdc, font);
                SetTextColor(hdc, color);
                let mut r = RECT { left: 14, top: y, right: rect.right - 14, bottom: y + size * 2 };
                let mut t = wide(&text);
                let h = DrawTextW(hdc, &mut t, &mut r, DT_WORDBREAK | DT_LEFT);
                y += h.max(size + 6) + 4;
                SelectObject(hdc, old);
                let _ = DeleteObject(font);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_TIMER => {
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = w.0 as u16;
            match vk {
                0x09 => {
                    // Tab
                    if let Some(q) = QUICK.lock().unwrap().as_mut() {
                        q.target = q.target.next();
                    }
                }
                0x71 => {
                    // F2
                    if let Some(q) = QUICK.lock().unwrap().as_mut() {
                        q.team = !q.team;
                    }
                }
                0x0D => quick_submit(), // Enter
                0x1B => {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                0x08 => {
                    // Backspace
                    if let Some(q) = QUICK.lock().unwrap().as_mut() {
                        q.input.pop();
                    }
                }
                0x56 => {
                    // V: Ctrl+V dán
                    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
                    if GetAsyncKeyState(0x11) < 0 {
                        if let Some(text) = clipboard_get() {
                            if let Some(q) = QUICK.lock().unwrap().as_mut() {
                                q.input.push_str(&text.replace(['\n', '\r'], " "));
                            }
                        }
                    }
                }
                _ => return DefWindowProcW(hwnd, msg, w, l),
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_CHAR => {
            let c = char::from_u32(w.0 as u32).unwrap_or('\0');
            if !c.is_control() {
                if let Some(q) = QUICK.lock().unwrap().as_mut() {
                    if q.input.chars().count() < 200 {
                        q.input.push(c);
                    }
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

fn toggle_quick() {
    let hwnd = QUICK.lock().unwrap().as_ref().map(|q| HWND(q.hwnd as *mut _));
    if let Some(hwnd) = hwnd {
        unsafe {
            if IsWindowVisible(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_HIDE);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetForegroundWindow(hwnd);
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(hwnd);
            }
        }
    }
}

fn main() {
    log("app start");
    let lines = Arc::new(Mutex::new(Lines { status: "Đang khởi động...".into(), ..Default::default() }));
    *LINES.lock().unwrap() = Some(lines.clone());

    let exe_dir = std::env::current_exe().unwrap();
    let key_raw = std::env::var("GEMINI_API_KEY").ok()
        .or_else(|| std::fs::read_to_string(exe_dir.with_file_name("key.txt")).ok())
        .unwrap_or_default();
    // Chỉ lấy chuỗi key thật (chữ/số/-/_ dài), bỏ chữ hướng dẫn/dấu cách trong key.txt.
    // Key Gemini mới dạng AQ.xxx.yyy có dấu chấm, phải giữ nguyên cả key.
    let key = key_raw.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.'))
        .map(|t| t.trim_matches('.'))
        .filter(|t| t.len() >= 20)
        .max_by_key(|t| t.len())
        .unwrap_or("")
        .to_string();
    let mut cfg = std::fs::read_to_string(exe_dir.with_file_name("config.txt"))
        .map(|t| parse_config(&t))
        .unwrap_or_default();
    if let Ok(p) = std::env::var("CS2_CONSOLE_LOG") {
        cfg.cs2_log = Some(std::path::PathBuf::from(p));
    }
    app_log(&format!(
        "khoi dong: co_key={} key_len={} model_chat={} model_voice={} dich_chat_sang={} own_name={}",
        !key.is_empty(), key.len(), cfg.gemini_model, cfg.voice_model, cfg.target_lang, cfg.own_name
    ));
    *QUICK_CFG.lock().unwrap() = Some((
        key.clone(),
        cfg.gemini_model.clone(),
        cfg.send_mode.clone(),
        cfg.chat_key_all,
        cfg.chat_key_team,
    ));
    let game_voice = cfg.game_voice;
    let voice_model = cfg.voice_model.clone();
    let chat_overlay = (
        cfg.chat_overlay_x, cfg.chat_overlay_y, cfg.chat_overlay_w,
        cfg.chat_overlay_h, cfg.chat_font, cfg.chat_alpha,
    );
    let inplace_key = cfg.inplace_key.clone();
    let inplace_lang = cfg.inplace_lang.clone();
    *CHAT_OPEN_KEYS.lock().unwrap() = (
        cfg.chat_key_all.to_ascii_uppercase() as u32,
        cfg.chat_key_team.to_ascii_uppercase() as u32,
    );
    if cfg!(feature = "chat") { start_chat(lines.clone(), key.clone(), cfg); }
    if cfg!(feature = "voice") && key.is_empty() {
        log("no api key"); lines.lock().unwrap().status = "Chưa có API key: tạo file key.txt cạnh file exe, dán key Gemini vào".into();
    } else if cfg!(feature = "voice") {
        let (tx, _) = broadcast::channel::<Vec<u8>>(64);
        match start_mic(tx.clone()) {
            Ok(stream) => { log("mic started"); std::mem::forget(stream); }
            Err(e) => { log(&format!("mic error: {e}")); lines.lock().unwrap().status = format!("Lỗi mic: {e}"); }
        }
        // Tiếng game (đồng đội nói tiếng gì cũng dịch Việt/Anh/Trung+pinyin).
        let (gtx, _) = broadcast::channel::<Vec<u8>>(64);
        if game_voice {
            start_game_audio(gtx.clone());
            log("game audio: chi nghe rieng cs2.exe");
        }
        let rt = tokio::runtime::Runtime::new().unwrap();
        let l1 = lines.clone(); let k1 = key.clone(); let r1 = tx.subscribe();
        let l2 = lines.clone(); let k2 = key.clone(); let r2 = tx.subscribe();
        let l3 = lines.clone(); let k3 = key.clone(); let r3 = gtx.subscribe();
        let l4 = lines.clone(); let k4 = key.clone(); let r4 = gtx.subscribe();
        let l5 = lines.clone(); let r5 = gtx.subscribe();
        let l6 = lines.clone(); let k6 = key.clone(); let r6 = tx.subscribe();
        std::thread::spawn(move || {
            rt.block_on(async move {
                if game_voice {
                    tokio::join!(
                        session(k6, voice_model.clone(), "vi", r6, l6, "mic-vi"),
                        session(k1, voice_model.clone(), "en", r1, l1, "mic-en"),
                        session(k2, voice_model.clone(), "zh", r2, l2, "mic-zh"),
                        session(k3, voice_model.clone(), "vi", r3, l3, "game-vi"),
                        session(k4, voice_model.clone(), "en", r4, l4, "game-en"),
                        session(key, voice_model.clone(), "zh", r5, l5, "game-zh"),
                    );
                } else {
                    tokio::join!(
                        session(k6, voice_model.clone(), "vi", r6, l6, "mic-vi"),
                        session(k1, voice_model.clone(), "en", r1, l1, "mic-en"),
                        session(k2, voice_model.clone(), "zh", r2, l2, "mic-zh"),
                    );
                }
            });
        });
    }

    unsafe {
        let hinst = GetModuleHandleW(None).unwrap();
        let class = wide("Cs2LiveTranslateOverlay");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: windows::Win32::Foundation::HINSTANCE(hinst.0),
            lpszClassName: PCWSTR(class.as_ptr()),
            hbrBackground: CreateSolidBrush(COLORREF(0x00101010)),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let sw = GetSystemMetrics(SM_CXSCREEN);
        let sh = GetSystemMetrics(SM_CYSCREEN);
        let (w, h) = (820.min(sw - 40), 340);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            PCWSTR(class.as_ptr()), PCWSTR(wide("CS2 Live Translate").as_ptr()),
            WS_POPUP | WS_VISIBLE,
            (sw - w) / 2, sh - h - 90, w, h,
            None, None, windows::Win32::Foundation::HINSTANCE(hinst.0), None,
        ).unwrap();
        SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_COLORKEY).unwrap();
        SetTimer(hwnd, 1, 120, None);

        if cfg!(feature = "chat") {
            // Cửa sổ gõ nhanh (ẩn lúc đầu), Ctrl+Shift+T bật/tắt.
            let qclass = wide("Cs2QuickTranslate");
            let qwc = WNDCLASSW {
                lpfnWndProc: Some(quick_wndproc),
                hInstance: windows::Win32::Foundation::HINSTANCE(hinst.0),
                lpszClassName: PCWSTR(qclass.as_ptr()),
                hbrBackground: CreateSolidBrush(COLORREF(0x00181818)),
                ..Default::default()
            };
            RegisterClassW(&qwc);
            let (qw, qh) = (760.min(sw - 40), 130);
            let qhwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TOOLWINDOW,
                PCWSTR(qclass.as_ptr()), PCWSTR(wide("Gõ nhanh dịch chat").as_ptr()),
                WS_POPUP,
                (sw - qw) / 2, (sh - qh - 620).max(10), qw, qh,
                None, None, windows::Win32::Foundation::HINSTANCE(hinst.0), None,
            ).unwrap();
            SetLayeredWindowAttributes(qhwnd, COLORREF(0), 240, LWA_ALPHA).unwrap();
            SetTimer(qhwnd, 1, 150, None);
            *QUICK.lock().unwrap() = Some(Quick {
                input: String::new(),
                target: if inplace_lang == "zh" { QuickTarget::Chinese } else { QuickTarget::English },
                team: false,
                status: String::new(),
                busy: false,
                hwnd: qhwnd.0 as isize,
            });
            // Khung dịch chat riêng kiểu CS2-Echo, đè cạnh vùng chat game (góc trái).
            let (cox, coy, cow, coh, cfont, calpha) = chat_overlay;
            *CHAT_FONT.lock().unwrap() = cfont;
            *CHAT_ALPHA.lock().unwrap() = calpha;
            let cclass = wide("Cs2ChatOverlay");
            let cwc = WNDCLASSW {
                lpfnWndProc: Some(chat_wndproc),
                hInstance: windows::Win32::Foundation::HINSTANCE(hinst.0),
                lpszClassName: PCWSTR(cclass.as_ptr()),
                hbrBackground: CreateSolidBrush(COLORREF(0x000A0A0A)),
                ..Default::default()
            };
            RegisterClassW(&cwc);
            let cw = cow.min(sw - 20);
            let ch = coh.min(sh - 20);
            let cy = if coy < 0 { (sh * 45 / 100).min(sh - ch - 10).max(10) } else { coy };
            let chwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                PCWSTR(cclass.as_ptr()), PCWSTR(wide("Dịch chat CS2").as_ptr()),
                WS_POPUP | WS_VISIBLE,
                cox, cy, cw, ch,
                None, None, windows::Win32::Foundation::HINSTANCE(hinst.0), None,
            ).unwrap();
            SetLayeredWindowAttributes(chwnd, COLORREF(0), calpha, LWA_ALPHA).unwrap();
            SetTimer(chwnd, 1, 200, None);
            *CHAT_HWND.lock().unwrap() = chwnd.0 as isize;
            app_log(&format!("khung chat kieu Echo: {cw}x{ch} tai ({cox},{cy}), Ctrl+Shift+O khoa/mo khoa"));

            use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT};
        let _ = RegisterHotKey(hwnd, HOTKEY_QUIT_ID, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, 0x51);
        app_log("thoat app: Ctrl+Shift+Q");
            match RegisterHotKey(hwnd, HOTKEY_ID, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, 0x54) {
                Ok(()) => app_log("go nhanh: Ctrl+Shift+T san sang"),
                Err(e) => app_log(&format!("go nhanh: dang ky Ctrl+Shift+T loi: {e}")),
            }
            match RegisterHotKey(hwnd, HOTKEY_CHAT_ID, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, 0x4F) {
                Ok(()) => app_log("khung chat: Ctrl+Shift+O khoa/mo khoa san sang"),
                Err(e) => app_log(&format!("khung chat: dang ky Ctrl+Shift+O loi: {e}")),
            }
            match RegisterHotKey(hwnd, HOTKEY_INPLACE_ID, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, 0x44) {
                Ok(()) => app_log("dich tai cho: Ctrl+Shift+D san sang"),
                Err(e) => app_log(&format!("dich tai cho: dang ky Ctrl+Shift+D loi: {e}")),
            }
            // Một nút duy nhất dịch tại chỗ, khỏi tổ hợp phím. Mặc định F8,
            // phím ít ai bind trong CS2; đổi trong config inplace_key=.
            let inplace_vk: u32 = match inplace_key.as_str() {
                "f9" => 0x78,
                "f10" => 0x79,
                "scrolllock" => 0x91,
                "pause" => 0x13,
                "insert" => 0x2D,
                "home" => 0x24,
                "end" => 0x23,
                _ => 0x78, // f9
            };
            *INPLACE_VK.lock().unwrap() = inplace_vk;
            // Không đăng ký phím tắt toàn cục cho nút dịch: móc phím chỉ ăn khi
            // CS2 ở trước và ô chat đang mở, còn lại phím đi qua như thường.
            match SetWindowsHookExW(
                WH_KEYBOARD_LL,
                Some(keyboard_hook),
                windows::Win32::Foundation::HINSTANCE(hinst.0),
                0,
            ) {
                Ok(hook) => {
                    std::mem::forget(hook);
                    app_log(&format!("dich tai cho: phim {inplace_key} san sang (chi khi o chat mo)"));
                }
                Err(e) => app_log(&format!("dich tai cho: moc phim loi: {e}")),
            }
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

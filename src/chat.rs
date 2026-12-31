//! Dịch tin nhắn chat CS2 từ `console.log` (launch option `-condebug`).
//!
//! Đường này không chèn vào tiến trình game, không đọc bộ nhớ game:
//! CS2 tự ghi console ra file, mình chỉ đọc file đó như một file text.
//! Format dòng chat (kiểm chứng từ CS2-Echo / CS2-Translator /
//! cs2-chat-translator, đều đọc console.log):
//!   `03/17 15:28:27  [ALL] PlayerName﹫Location [DEAD]: message`
//!   `03/17 15:28:27  [CT] PlayerName: message`

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub channel: String, // ALL / CT / T / ...
    pub name: String,
    pub location: Option<String>,
    pub dead: bool,
    pub message: String,
}

const KNOWN_STATUS: [&str; 4] = ["DEAD", "SPEC", "SPECTATOR", "GHOST"];

fn is_datetime_prefix(s: &str) -> bool {
    // "03/17 15:28:27" — 14 ký tự, vị trí cố định.
    let b = s.as_bytes();
    b.len() == 14
        && b[2] == b'/'
        && b[5] == b' '
        && b[8] == b':'
        && b[11] == b':'
        && b.iter()
            .enumerate()
            .all(|(i, c)| matches!(i, 2 | 5 | 8 | 11) || c.is_ascii_digit())
}

/// Parse một dòng console.log. Trả None nếu không phải dòng chat.
pub fn parse_line(line: &str) -> Option<ChatMessage> {
    let line = line.trim_end_matches(['\r', '\n']).trim_start_matches('\u{feff}');
    // Dòng chat bắt đầu bằng datetime, rồi 2 dấu cách, rồi [CHANNEL].
    // Neo vào đầu dòng để tin nhắn giả mạo chứa "  [ALL] x: y" trong
    // nội dung không bị parse thành tin của người khác.
    if line.len() < 14 + 2 + 3 || !is_datetime_prefix(&line[..14]) {
        return None;
    }
    let rest = &line[14..];
    let rest = rest.strip_prefix("  [")?;
    let close = rest.find(']')?;
    let channel = &rest[..close];
    // Chỉ chat người thật: ALL/CT/T. Radio ném bom, thông báo hệ thống,
    // killfeed và mọi dòng log khác đều bị loại ở đây.
    if !matches!(channel, "ALL" | "CT" | "T") {
        return None;
    }
    let after = rest[close + 1..].strip_prefix(' ')?;

    // Tách "tên[﹫vị trí] [DEAD]: nội dung" tại ": " đầu tiên
    // (sau ﹫ nếu có, vì vị trí không chứa ": ").
    let (head, message) = match after.find('﹫') {
        Some(loc_at) => {
            let tail = &after[loc_at..];
            let sep = tail.find(": ")?;
            (&after[..loc_at + sep], &tail[sep + 2..])
        }
        None => {
            let sep = after.find(": ")?;
            (&after[..sep], &after[sep + 2..])
        }
    };
    let message = message.trim();
    if message.is_empty() {
        return None;
    }

    let (name_part, mut location) = match head.find('﹫') {
        Some(i) => (&head[..i], Some(head[i + '﹫'.len_utf8()..].trim().to_string())),
        None => (head, None),
    };
    // Bóc trạng thái cuối kiểu " [DEAD]" khỏi tên hoặc vị trí.
    let mut dead = false;
    let strip_status = |s: &str| -> (String, bool) {
        let s = s.trim_end();
        if s.ends_with(']') {
            if let Some(open) = s.rfind(" [") {
                let tag = &s[open + 2..s.len() - 1];
                if KNOWN_STATUS.contains(&tag) {
                    return (s[..open].trim_end().to_string(), tag == "DEAD");
                }
            }
        }
        (s.to_string(), false)
    };
    if let Some(loc) = location.take() {
        let (clean, d) = strip_status(&loc);
        dead |= d;
        location = if clean.is_empty() { None } else { Some(clean) };
    }
    let (name, d) = strip_status(name_part);
    dead |= d;
    let name = name.replace('\u{200e}', "").trim().to_string();
    if name.is_empty() {
        return None;
    }
    Some(ChatMessage {
        channel: channel.to_string(),
        name,
        location,
        dead,
        message: message.to_string(),
    })
}

/// Câu radio/chatwheel của nhân vật (cheer, negative, ném bom...).
/// Trên màn hình trông giống chat người thật, nhưng là câu mẫu của game,
/// bỏ qua luôn để khỏi tốn token dịch.
pub fn is_radio_phrase(message: &str) -> bool {
    let bare: String = message
        .trim()
        .trim_end_matches(['!', '.', '?'])
        .to_lowercase();
    // Token chatwheel thô nếu log ghi nguyên mã thay vì chữ đã dịch.
    if bare.starts_with("#chatwheel_") || bare.starts_with("chatwheel_") {
        return true;
    }
    // Câu mẫu radio Z/X/C và chat wheel C/V của CS2, tra từ danh sách
    // lệnh radio + token Chatwheel mặc định của game.
    const RADIO: &[&str] = &[
        "cheer", "negative", "affirmative", "roger", "roger that", "compliment",
        "nice", "thanks", "thank you", "sorry", "pep talk", "yes", "no",
        "enemy spotted", "sniper spotted", "bomb carrier spotted",
        "multiple enemies here", "one enemy here", "one enemy left",
        "two enemies left", "enemy down", "heard noise", "need backup",
        "stick together team", "stick together", "hold this position",
        "hold position", "follow me", "following you", "go go go", "fall back",
        "regroup team", "regroup", "taking fire need assistance", "report in",
        "reporting in", "sector clear", "in position", "covering you",
        "cover me", "on my way", "get out of there it's gonna blow",
        "she's gonna blow", "fire in the hole", "throwing flashbang",
        "throwing smoke", "throwing molotov", "throwing incendiary",
        "throwing he grenade", "throwing grenade", "throwing decoy",
        "need a drop", "need decoy", "need smoke", "need grenade", "need fire",
        "need flash", "need quiet", "request spend", "request weapon",
        "request eco round", "eco round", "spend round", "need plan",
        "a plan", "b plan", "mid plan", "go a", "go b", "bombsite a",
        "bombsite b", "i fix bomb", "guarding bomb", "bomb at",
        "i have the bomb", "we have the bomb", "dropped bomb", "get hostage",
        "take point", "get out", "nice shot", "planting", "defusing",
    ];
    RADIO.contains(&bare.as_str())
}

/// Tin này có đáng gọi API dịch không?
pub fn needs_translation(message: &str) -> bool {
    let msg = message.trim();
    if msg.chars().count() < 3 {
        return false;
    }
    if !msg.chars().any(|c| c.is_alphabetic()) {
        return false; // "123", "???", "+1"
    }
    let bare: String = msg
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect();
    let bare = bare.trim();
    const TRIVIAL: [&str; 24] = [
        "gg", "wp", "ez", "nt", "hf", "gl", "glhf", "gh", "ns", "gj", "ty", "thx", "ok", "oke",
        "yes", "no", "lol", "lmao", "haha", "rush", "rush b", "eco", "force", "save",
    ];
    if TRIVIAL.contains(&bare) {
        return false;
    }
    if bare.starts_with("http") || bare.contains("www ") {
        return false;
    }
    // Đã là tiếng Việt có dấu thì thôi.
    const VI: &str = "ăâđêôơưáàảãạấầẩẫậắằẳẵặéèẻẽẹếềểễệíìỉĩịóòỏõọốồổỗộớờởỡợúùủũụứừửữựýỳỷỹỵ";
    if msg.to_lowercase().chars().any(|c| VI.contains(c)) {
        return false;
    }
    true
}

// ---------- Cấu hình (config.txt cạnh exe, key=value) ----------

#[derive(Debug, Clone)]
pub struct ChatConfig {
    pub cs2_log: Option<PathBuf>,
    pub own_name: String,
    pub target_lang: String, // mã: vi / en / zh...
    pub gemini_model: String,
    pub chat_lines: usize,
    /// "clipboard" (mặc định): dịch xong copy, anh dán Ctrl+V vào chat.
    /// "cfg": ghi message.cfg, anh bấm phím bind exec để gửi luôn.
    /// "auto": như Kysen — tự mở chat CS2, dán bản dịch, Enter gửi thẳng.
    pub send_mode: String,
    /// Phím mở chat trong CS2 (mặc định game: y = all, u = team).
    pub chat_key_all: char,
    pub chat_key_team: char,
    /// Dịch giọng trong game (đồng đội nói tiếng gì cũng sang Việt/Anh/Trung).
    pub game_voice: bool,
    /// Model dịch giọng trực tiếp, đổi trong config.txt không cần build lại.
    pub voice_model: String,
    /// Khung dịch chat riêng kiểu CS2-Echo, đè cạnh vùng chat game.
    /// x/y = vị trí góc trái trên (y=-1: tự đặt giữa màn hình lệch xuống),
    /// w/h = kích thước, font = cỡ chữ bản dịch, alpha = độ đậm nền 0-255.
    pub chat_overlay_x: i32,
    pub chat_overlay_y: i32,
    pub chat_overlay_w: i32,
    pub chat_overlay_h: i32,
    pub chat_font: i32,
    pub chat_alpha: u8,
    /// Một nút dịch tại chỗ khi đang gõ trong ô chat CS2.
    /// f8 (mặc định) / f9 / f10 / scrolllock / pause / insert / home / end.
    pub inplace_key: String,
    /// Ngôn ngữ dịch khi nhập/gõ nhanh: en (mặc định) hoặc zh.
    pub inplace_lang: String,
}

impl Default for ChatConfig {
    fn default() -> Self {
        Self {
            cs2_log: None,
            own_name: String::new(),
            target_lang: "vi".into(),
            gemini_model: "gemini-3.5-flash-lite".into(),
            chat_lines: 6,
            send_mode: "clipboard".into(),
            chat_key_all: 'y',
            chat_key_team: 'u',
            game_voice: true,
            voice_model: "gemini-4-live-translate".into(),
            chat_overlay_x: 12,
            chat_overlay_y: -1,
            chat_overlay_w: 430,
            chat_overlay_h: 360,
            chat_font: 19,
            chat_alpha: 165,
            inplace_key: "f9".into(),
            inplace_lang: "en".into(),
        }
    }
}

pub fn parse_config(text: &str) -> ChatConfig {
    let mut cfg = ChatConfig::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim().to_lowercase(), v.trim().trim_matches('"'));
        match k.as_str() {
            "cs2_log" if !v.is_empty() => cfg.cs2_log = Some(PathBuf::from(v)),
            "own_name" => cfg.own_name = v.to_string(),
            "target_lang" if !v.is_empty() => cfg.target_lang = v.to_string(),
            "gemini_model" if !v.is_empty() => cfg.gemini_model = v.to_string(),
            "chat_lines" => {
                if let Ok(n) = v.parse::<usize>() {
                    cfg.chat_lines = n.clamp(1, 10);
                }
            }
            "chat_overlay_x" => {
                if let Ok(n) = v.parse::<i32>() { cfg.chat_overlay_x = n.clamp(0, 10000); }
            }
            "chat_overlay_y" => {
                if let Ok(n) = v.parse::<i32>() { cfg.chat_overlay_y = n.clamp(-1, 10000); }
            }
            "chat_overlay_w" => {
                if let Ok(n) = v.parse::<i32>() { cfg.chat_overlay_w = n.clamp(240, 1600); }
            }
            "chat_overlay_h" => {
                if let Ok(n) = v.parse::<i32>() { cfg.chat_overlay_h = n.clamp(140, 1200); }
            }
            "chat_font" => {
                if let Ok(n) = v.parse::<i32>() { cfg.chat_font = n.clamp(12, 36); }
            }
            "chat_alpha" => {
                if let Ok(n) = v.parse::<i32>() { cfg.chat_alpha = n.clamp(0, 255) as u8; }
            }
            "inplace_lang" => {
                let k = v.to_lowercase();
                if ["en", "zh"].contains(&k.as_str()) {
                    cfg.inplace_lang = k;
                }
            }
            "inplace_key" => {
                let k = v.to_lowercase();
                if ["f8", "f9", "f10", "scrolllock", "pause", "insert", "home", "end"]
                    .contains(&k.as_str())
                {
                    cfg.inplace_key = k;
                }
            }
            "send_mode" if ["cfg", "clipboard", "auto"].contains(&v) => {
                cfg.send_mode = v.to_string()
            }
            "chat_key_all" => {
                if let Some(c) = v.chars().next().filter(|c| c.is_ascii_alphanumeric()) {
                    cfg.chat_key_all = c.to_ascii_lowercase();
                }
            }
            "chat_key_team" => {
                if let Some(c) = v.chars().next().filter(|c| c.is_ascii_alphanumeric()) {
                    cfg.chat_key_team = c.to_ascii_lowercase();
                }
            }
            "game_voice" => cfg.game_voice = !matches!(v, "0" | "off" | "false" | "no"),
            "voice_model" if !v.is_empty() => cfg.voice_model = v.trim_start_matches("models/").to_string(),
            _ => {}
        }
    }
    cfg
}

pub fn target_lang_name(code: &str) -> &str {
    match code {
        "vi" => "Vietnamese",
        "en" => "English",
        "zh" | "zh-Hans" | "zh-CN" => "Simplified Chinese",
        "ru" => "Russian",
        "ko" => "Korean",
        "ja" => "Japanese",
        other => other,
    }
}

// ---------- Tự tìm console.log qua thư viện Steam ----------

/// Rút các đường dẫn `"path" "..."` từ libraryfolders.vdf.
pub fn parse_library_folders(vdf: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for line in vdf.lines() {
        let mut rest = line;
        while let Some(at) = rest.find("\"path\"") {
            rest = &rest[at + 6..];
            let Some(start) = rest.find('"') else { break };
            let Some(end) = rest[start + 1..].find('"') else { break };
            let p = &rest[start + 1..start + 1 + end];
            out.push(PathBuf::from(p.replace("\\\\", "\\")));
            rest = &rest[start + 1 + end + 1..];
        }
    }
    out
}

pub fn console_log_candidates(steam_roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for root in steam_roots {
        // root có thể là thư mục Steam hoặc thư mục thư viện (SteamLibrary).
        for base in [
            root.join("steamapps/common/Counter-Strike Global Offensive/game/csgo/console.log"),
            root.join("common/Counter-Strike Global Offensive/game/csgo/console.log"),
        ] {
            if !out.contains(&base) {
                out.push(base);
            }
        }
    }
    out
}

/// Tìm console.log: đường dẫn cấu hình tay trước, rồi các thư viện Steam.
pub fn find_console_log(cfg: &ChatConfig, steam_roots: &[PathBuf]) -> Option<PathBuf> {
    if let Some(p) = &cfg.cs2_log {
        // Cho phép trỏ vào thư mục CS2 thay vì file.
        let cand = if p.extension().is_some_and(|e| e == "log") {
            p.clone()
        } else {
            p.join("game/csgo/console.log")
        };
        if cand.exists() {
            return Some(cand);
        }
    }
    let mut roots: Vec<PathBuf> = steam_roots.to_vec();
    for root in steam_roots {
        let vdf = root.join("steamapps/libraryfolders.vdf");
        if let Ok(text) = std::fs::read_to_string(&vdf) {
            roots.extend(parse_library_folders(&text));
        }
    }
    console_log_candidates(&roots).into_iter().find(|p| p.exists())
}

pub fn default_steam_roots() -> Vec<PathBuf> {
    [
        r"C:\Program Files (x86)\Steam",
        r"C:\Program Files\Steam",
        r"D:\Steam",
        r"D:\SteamLibrary",
        r"E:\Steam",
        r"E:\SteamLibrary",
        r"F:\SteamLibrary",
    ]
    .iter()
    .map(PathBuf::from)
    .collect()
}

// ---------- Đọc nối đuôi file (tail) ----------

pub struct LogTail {
    path: PathBuf,
    pos: u64,
    partial: Vec<u8>,
}

impl LogTail {
    /// Mở file, nhảy tới cuối (không dịch lại chat cũ).
    pub fn open_at_end(path: &Path) -> std::io::Result<Self> {
        let pos = std::fs::metadata(path)?.len();
        Ok(Self { path: path.to_path_buf(), pos, partial: Vec::new() })
    }

    /// Đọc các dòng mới hoàn chỉnh kể từ lần gọi trước.
    /// File bị cắt ngắn (CS2 khởi động lại) thì đọc lại từ đầu.
    pub fn poll(&mut self) -> std::io::Result<Vec<String>> {
        let len = std::fs::metadata(&self.path)?.len();
        if len < self.pos {
            self.pos = 0;
            self.partial.clear();
        }
        if len == self.pos {
            return Ok(Vec::new());
        }
        let mut f = std::fs::File::open(&self.path)?;
        f.seek(SeekFrom::Start(self.pos))?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        self.pos += buf.len() as u64;
        self.partial.extend_from_slice(&buf);
        let mut lines = Vec::new();
        while let Some(nl) = self.partial.iter().position(|&b| b == b'\n') {
            let raw: Vec<u8> = self.partial.drain(..=nl).collect();
            lines.push(String::from_utf8_lossy(&raw).trim_end_matches(['\r', '\n']).to_string());
        }
        Ok(lines)
    }
}

// ---------- Dịch bằng Gemini (text, key free) ----------

pub fn gemini_request_body(message: &str, target_lang: &str) -> String {
    let prompt = format!(
        "Translate this Counter-Strike 2 in-game chat message into {}.\n\
         Rules: reply with ONLY the translation, no quotes, no explanation. \
         Keep player names and map callouts (banana, long, short, connector, mid, ramp, heaven, jungle, apps, palace, ct, t spawn) as-is. \
         Keep slang and profanity meaning, do not censor. \
         The message may be Vietnamese typed without diacritics (for example 'day b di con 2 thang'); interpret it as Vietnamese in context. \
         If it is already in {}, reply with it unchanged.\n\
         Message: {}",
        target_lang_name(target_lang),
        target_lang_name(target_lang),
        message
    );
    serde_json::json!({
        "contents": [{"parts": [{"text": prompt}]}],
        "generationConfig": {"temperature": 0.2, "maxOutputTokens": 256}
    })
    .to_string()
}

pub fn gemini_parse_response(body: &str) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("Gemini trả JSON lạ: {e}"))?;
    if let Some(err) = v.pointer("/error/message").and_then(|x| x.as_str()) {
        return Err(format!("Gemini lỗi: {err}"));
    }
    let parts = v
        .pointer("/candidates/0/content/parts")
        .and_then(|p| p.as_array())
        .ok_or("Gemini không trả nội dung (có thể bị chặn hoặc hết quota)")?;
    let text: String = parts
        .iter()
        .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
        .collect();
    let text = text.trim().trim_matches('"').trim().to_string();
    if text.is_empty() {
        return Err("Gemini trả rỗng".into());
    }
    Ok(text)
}

pub struct Translator {
    pub api_key: String,
    pub model: String,
    pub target_lang: String,
    /// Cho phép trỏ sang server giả khi test; mặc định API thật.
    pub base_url: String,
    cache: HashMap<String, String>,
}

impl Translator {
    pub fn new(api_key: String, model: String, target_lang: String) -> Self {
        Self {
            api_key,
            model,
            target_lang,
            base_url: std::env::var("GEMINI_BASE_URL")
                .unwrap_or_else(|_| "https://generativelanguage.googleapis.com".into()),
            cache: HashMap::new(),
        }
    }

    pub fn translate(&mut self, message: &str) -> Result<String, String> {
        if let Some(hit) = self.cache.get(message) {
            return Ok(hit.clone());
        }
        if self.api_key.is_empty() {
            return Err("chưa có API key".into());
        }
        let url = format!(
            "{}/v1beta/models/{}:generateContent",
            self.base_url.trim_end_matches('/'),
            self.model
        );
        static PROVIDER: std::sync::Once = std::sync::Once::new();
        PROVIDER.call_once(|| {
            let _ = rustls::crypto::ring::default_provider().install_default();
        });
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(std::time::Duration::from_secs(10)))
            .build()
            .into();
        let mut resp = agent
            .post(&url)
            .header("x-goog-api-key", &self.api_key)
            .header("content-type", "application/json")
            .send(gemini_request_body(message, &self.target_lang))
            .map_err(|e| format!("gọi Gemini thất bại: {e}"))?;
        let body = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| format!("đọc phản hồi Gemini thất bại: {e}"))?;
        let out = gemini_parse_response(&body)?;
        if self.cache.len() > 500 {
            self.cache.clear();
        }
        self.cache.insert(message.to_string(), out.clone());
        Ok(out)
    }
}

/// Dòng hiện trên overlay: `[ALL] Tên: bản dịch` (giữ gốc nếu chưa dịch được).
pub fn display_line(msg: &ChatMessage, translated: Option<&str>) -> String {
    let dead = if msg.dead { " [DEAD]" } else { "" };
    match translated {
        Some(t) if t != msg.message => format!("[{}] {}{}: {}", msg.channel, msg.name, dead, t),
        _ => format!("[{}] {}{}: {}", msg.channel, msg.name, dead, msg.message),
    }
}

/// Ngôn ngữ đích khi gõ nhanh để gửi: tiếng Việt -> Anh / Trung.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickTarget {
    English,
    Chinese,
}

impl QuickTarget {
    pub fn next(self) -> Self {
        match self {
            Self::English => Self::Chinese,
            Self::Chinese => Self::English,
        }
    }
    pub fn lang_code(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::Chinese => "zh",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::Chinese => "中文",
        }
    }
}

/// Nội dung message.cfg để gửi chat bằng bind `exec message` trong CS2.
/// Lọc ký tự có thể phá lệnh console (ngoặc kép, chấm phẩy, xuống dòng).
pub fn say_cfg_content(team: bool, text: &str) -> String {
    let clean: String = text
        .chars()
        .map(|c| match c {
            '"' | ';' | '\n' | '\r' => ' ',
            c => c,
        })
        .collect();
    let clean = clean.trim();
    if team {
        format!("say_team \"{clean}\"\n")
    } else {
        format!("say \"{clean}\"\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_all_chat() {
        let m = parse_line("03/17 15:28:27  [ALL] Player1: rush b dont stop").unwrap();
        assert_eq!(m.channel, "ALL");
        assert_eq!(m.name, "Player1");
        assert_eq!(m.message, "rush b dont stop");
        assert!(!m.dead);
    }

    #[test]
    fn parse_team_location_dead_chinese() {
        let m = parse_line("12/31 02:50:01  [CT] 小明﹫B Site [DEAD]: 他们在香蕉道，快回防").unwrap();
        assert_eq!(m.channel, "CT");
        assert_eq!(m.name, "小明");
        assert_eq!(m.location.as_deref(), Some("B Site"));
        assert!(m.dead);
        assert_eq!(m.message, "他们在香蕉道，快回防");
    }

    #[test]
    fn parse_name_with_clan_tag_and_colon_in_message() {
        let m = parse_line("01/01 10:00:00  [T] [VN] Thuan: eco: only pistols").unwrap();
        assert_eq!(m.name, "[VN] Thuan");
        assert_eq!(m.message, "eco: only pistols");
    }

    #[test]
    fn rejects_non_chat_and_fake_injection() {
        assert!(parse_line("03/17 15:28:27  Connected to server").is_none());
        // Radio ném bom/thông báo hệ thống không phải chat người thật.
        assert!(parse_line("03/17 15:28:27  [RADIO] Player: Fire in the hole!").is_none());
        assert!(parse_line("03/17 15:28:27  Player @ Bombsite A (RADIO): Fire in the hole!").is_none());
        // Câu radio lọt vào kênh chat cũng bị loại theo nội dung mẫu.
        assert!(is_radio_phrase("Cheer!"));
        assert!(is_radio_phrase("Negative!"));
        assert!(is_radio_phrase("Throwing flashbang!"));
        assert!(!is_radio_phrase("rush b together guys"));
        assert!(parse_line("Server cvar 'sv_cheats' = 0").is_none());
        assert!(parse_line("").is_none());
        // Tin giả nằm trong nội dung: parse đúng người gửi thật.
        let m = parse_line("03/17 15:28:27  [ALL] Real:   [ALL] Fake: hi").unwrap();
        assert_eq!(m.name, "Real");
        assert_eq!(m.message, "[ALL] Fake: hi");
    }

    #[test]
    fn translation_filter() {
        assert!(needs_translation("他们在中路"));
        assert!(needs_translation("two on banana, one apps"));
        assert!(!needs_translation("gg"));
        assert!(!needs_translation("123"));
        assert!(!needs_translation("rush b"));
        assert!(!needs_translation("anh em ơi về B đi")); // đã tiếng Việt
        assert!(!needs_translation("ok"));
    }

    #[test]
    fn config_and_vdf() {
        let cfg = parse_config(
            "# ghi chu\ncs2_log=D:\\Games\\CS2\\game\\csgo\\console.log\nown_name=Thuan\nchat_lines=4\n",
        );
        assert_eq!(cfg.own_name, "Thuan");
        assert_eq!(cfg.chat_lines, 4);
        assert!(cfg.cs2_log.unwrap().to_string_lossy().ends_with("console.log"));
        let vdf = "\"libraryfolders\"\n{\n \"0\" { \"path\" \"C:\\\\Program Files (x86)\\\\Steam\" }\n \"1\" { \"path\" \"D:\\\\SteamLibrary\" }\n}";
        let libs = parse_library_folders(vdf);
        assert_eq!(libs.len(), 2);
        assert_eq!(libs[1], PathBuf::from(r"D:\SteamLibrary"));
    }

    #[test]
    fn gemini_payload_and_parse() {
        let body = gemini_request_body("他们在香蕉道", "vi");
        assert!(body.contains("Vietnamese"));
        let ok = r#"{"candidates":[{"content":{"parts":[{"text":"Chúng nó ở banana"}]}}]}"#;
        assert_eq!(gemini_parse_response(ok).unwrap(), "Chúng nó ở banana");
        let err = r#"{"error":{"message":"API key not valid"}}"#;
        assert!(gemini_parse_response(err).is_err());
    }

    #[test]
    fn quick_target_and_say_cfg() {
        assert_eq!(QuickTarget::English.next(), QuickTarget::Chinese);
        assert_eq!(QuickTarget::Chinese.next().lang_code(), "en");
        assert_eq!(
            say_cfg_content(false, "rush B \"now\"; quit"),
            "say \"rush B  now   quit\"\n"
        );
        assert_eq!(say_cfg_content(true, "他们在香蕉道"), "say_team \"他们在香蕉道\"\n");
        let cfg = parse_config("send_mode=cfg\n");
        assert_eq!(cfg.send_mode, "cfg");
        assert_eq!(parse_config("send_mode=lungtung\n").send_mode, "clipboard");
    }

    #[test]
    fn tail_reads_new_lines_partial_and_truncate() {
        let dir = std::env::temp_dir().join(format!("cs2tail{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("console.log");
        std::fs::write(&path, "old line\n").unwrap();
        let mut tail = LogTail::open_at_end(&path).unwrap();
        assert!(tail.poll().unwrap().is_empty()); // không lấy dòng cũ
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        write!(f, "03/17 15:28:27  [ALL] A: hello\r\npartial").unwrap();
        f.flush().unwrap();
        let lines = tail.poll().unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(parse_line(&lines[0]).unwrap().message, "hello");
        write!(f, " done\n").unwrap();
        f.flush().unwrap();
        assert_eq!(tail.poll().unwrap(), vec!["partial done".to_string()]);
        drop(f);
        std::fs::write(&path, "fresh\n").unwrap(); // CS2 restart cắt file
        assert_eq!(tail.poll().unwrap(), vec!["fresh".to_string()]);
        std::fs::remove_dir_all(&dir).ok();
    }
}

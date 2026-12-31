//! Phan biet giong dong doi: model ReDimNet2-B1 trich dau van giong,
//! quet HUD dung mot lan dau cho moi nguoi de gan mau/ten, sau do
//! chi dung dau van giong, khong quet HUD nua.

pub const MAX_SPEAKERS: usize = 4;
pub const MATCH_THRESHOLD: f32 = 0.45;

#[derive(Clone, Debug)]
pub struct Speaker {
    pub id: usize,
    pub embedding: Vec<f32>,
    pub turns: u32,
    /// Mau game doc tu HUD lan dau (None = chua quet duoc).
    pub hud_color: Option<(u8, u8, u8)>,
    pub hud_name: Option<String>,
}

#[derive(Default)]
pub struct SpeakerTracker {
    pub speakers: Vec<Speaker>,
    pub last_id: Option<usize>,
}

pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let (mut dot, mut na, mut nb) = (0f32, 0f32, 0f32);
    for i in 0..a.len().min(b.len()) {
        dot += a[i] * b[i];
        na += a[i] * a[i];
        nb += b[i] * b[i];
    }
    if na == 0.0 || nb == 0.0 { 0.0 } else { dot / (na.sqrt() * nb.sqrt()) }
}

pub enum Identify {
    /// Giong da biet, khong can quet HUD.
    Known(usize),
    /// Giong moi: can quet HUD mot lan de gan mau/ten.
    NewNeedsHud(usize),
}

impl SpeakerTracker {
    /// Nhan dien mot luot noi tu dau van giong.
    /// Luot qua ngan (embedding None) giu nhan nguoi truoc.
    pub fn identify(&mut self, embedding: Option<Vec<f32>>) -> Option<Identify> {
        let emb = match embedding {
            Some(e) => e,
            None => return self.last_id.map(Identify::Known),
        };
        let mut best: Option<(usize, f32)> = None;
        for s in &self.speakers {
            let c = cosine(&emb, &s.embedding);
            if best.map(|(_, bc)| c > bc).unwrap_or(true) {
                best = Some((s.id, c));
            }
        }
        if let Some((id, score)) = best {
            if score >= MATCH_THRESHOLD {
                // Cap nhat trung binh truot de dau van on dinh dan.
                let s = self.speakers.iter_mut().find(|s| s.id == id).unwrap();
                let w = 1.0 / (s.turns.min(10) as f32 + 1.0);
                for i in 0..s.embedding.len().min(emb.len()) {
                    s.embedding[i] = s.embedding[i] * (1.0 - w) + emb[i] * w;
                }
                s.turns += 1;
                self.last_id = Some(id);
                return Some(Identify::Known(id));
            }
        }
        if self.speakers.len() < MAX_SPEAKERS {
            let id = self.speakers.len() + 1;
            self.speakers.push(Speaker {
                id,
                embedding: emb,
                turns: 1,
                hud_color: None,
                hud_name: None,
            });
            self.last_id = Some(id);
            return Some(Identify::NewNeedsHud(id));
        }
        // Da du 4 nguoi ma giong la: gan vao cum giong nhat, khong tao them.
        let id = best.map(|(id, _)| id).unwrap_or(1);
        self.last_id = Some(id);
        Some(Identify::Known(id))
    }

    /// Gan mau/ten doc tu HUD cho nguoi moi (chi goi mot lan dau).
    pub fn bind_hud(&mut self, id: usize, color: (u8, u8, u8), name: Option<String>) {
        if let Some(s) = self.speakers.iter_mut().find(|s| s.id == id) {
            s.hud_color = Some(color);
            s.hud_name = name;
        }
    }

    pub fn label(&self, id: usize) -> String {
        match self.speakers.iter().find(|s| s.id == id) {
            Some(s) => match &s.hud_name {
                Some(n) => n.clone(),
                None => format!("Người {}", s.id),
            },
            None => "Đồng đội".to_string(),
        }
    }

    pub fn reset_match(&mut self) {
        self.speakers.clear();
        self.last_id = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn emb(seed: f32) -> Vec<f32> {
        (0..192).map(|i| ((i as f32 + seed) * 0.37).sin()).collect()
    }

    #[test]
    fn new_speaker_needs_hud_once_then_known() {
        let mut t = SpeakerTracker::default();
        match t.identify(Some(emb(1.0))) {
            Some(Identify::NewNeedsHud(1)) => {}
            _ => panic!("first turn must need HUD"),
        }
        t.bind_hud(1, (255, 200, 0), Some("Vang".into()));
        match t.identify(Some(emb(1.0))) {
            Some(Identify::Known(1)) => {}
            _ => panic!("second turn must be known, no HUD"),
        }
        assert_eq!(t.label(1), "Vang");
    }

    #[test]
    fn short_turn_keeps_previous() {
        let mut t = SpeakerTracker::default();
        t.identify(Some(emb(2.0)));
        match t.identify(None) {
            Some(Identify::Known(1)) => {}
            _ => panic!("short turn keeps previous speaker"),
        }
    }

    #[test]
    fn caps_at_four_speakers() {
        let mut t = SpeakerTracker::default();
        for seed in [1.0, 50.0, 100.0, 150.0, 200.0, 250.0] {
            t.identify(Some(emb(seed)));
        }
        assert!(t.speakers.len() <= MAX_SPEAKERS);
    }
}

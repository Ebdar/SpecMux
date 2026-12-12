use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};

pub struct Metrics {
    pub requests: AtomicU64,
    pub kv_deduped: AtomicU64,
    pub kv_saved_chars: AtomicU64,
    pub killswitch_aborts: AtomicU64,
    pub ram_hits: AtomicU64,
    pub moe_warmups: AtomicU64,
    pub saved_ms: AtomicU64,
    pub gpu_busy: AtomicBool,
    events: Mutex<VecDeque<String>>,
}

impl Metrics {
    pub fn new() -> Self {
        let mut initial = VecDeque::with_capacity(32);
        initial.push_back("SpecMux v1.0 готов к работе (порт 8081 -> 8080)".to_string());
        Self {
            requests: AtomicU64::new(0),
            kv_deduped: AtomicU64::new(0),
            kv_saved_chars: AtomicU64::new(0),
            killswitch_aborts: AtomicU64::new(0),
            ram_hits: AtomicU64::new(0),
            moe_warmups: AtomicU64::new(0),
            saved_ms: AtomicU64::new(0),
            gpu_busy: AtomicBool::new(false),
            events: Mutex::new(initial),
        }
    }

    pub fn log(&self, tag: &str, msg: &str) {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let h = (secs / 3600) % 24;
        let m = (secs / 60) % 60;
        let s = secs % 60;
        let line = format!("[{:02}:{:02}:{:02}] [{}] {}", h, m, s, tag, msg);

        if let Ok(mut guard) = self.events.lock() {
            if guard.len() >= 25 {
                guard.pop_front();
            }
            guard.push_back(line);
        }
    }

    pub fn recent_events(&self) -> Vec<String> {
        self.events
            .lock()
            .map(|g| g.iter().rev().cloned().collect())
            .unwrap_or_default()
    }

    pub fn reset(&self) {
        self.requests.store(0, Ordering::Relaxed);
        self.kv_deduped.store(0, Ordering::Relaxed);
        self.kv_saved_chars.store(0, Ordering::Relaxed);
        self.killswitch_aborts.store(0, Ordering::Relaxed);
        self.ram_hits.store(0, Ordering::Relaxed);
        self.moe_warmups.store(0, Ordering::Relaxed);
        self.saved_ms.store(0, Ordering::Relaxed);
        self.log("SYSTEM", "Счётчики статистики сброшены");
    }
}
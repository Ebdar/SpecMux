use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};

pub struct Metrics {
    pub gpu_busy: AtomicBool,
    pub requests: AtomicU64,
    pub kv_deduped: AtomicU64,
    pub kv_saved_chars: AtomicU64,
    pub killswitch_aborts: AtomicU64,
    pub loop_breaks: AtomicU64,
    pub ram_hits: AtomicU64,
    pub exact_cache_hits: AtomicU64,
    pub repo_map_injects: AtomicU64,
    pub moe_warmups: AtomicU64,
    pub saved_ms: AtomicU64,
    pub logs: Mutex<VecDeque<String>>,
}

impl Metrics {
    pub fn new() -> Self {
        let m = Self {
            gpu_busy: AtomicBool::new(false),
            requests: AtomicU64::new(0),
            kv_deduped: AtomicU64::new(0),
            kv_saved_chars: AtomicU64::new(0),
            killswitch_aborts: AtomicU64::new(0),
            loop_breaks: AtomicU64::new(0),
            ram_hits: AtomicU64::new(0),
            exact_cache_hits: AtomicU64::new(0),
            repo_map_injects: AtomicU64::new(0),
            moe_warmups: AtomicU64::new(0),
            saved_ms: AtomicU64::new(0),
            logs: Mutex::new(VecDeque::with_capacity(48)),
        };
        m.log("SpecMux", "v1.1 CPU+GPU Co-Processor ready (8081 -> 8080)");
        m
    }

    pub fn log(&self, tag: &str, msg: &str) {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let h = (secs / 3600) % 24;
        let m = (secs / 60) % 60;
        let s = secs % 60;
        let line = format!("[{:02}:{:02}:{:02}] [{}] {}", h, m, s, tag, msg);
        if let Ok(mut logs) = self.logs.lock() {
            if logs.len() >= 40 {
                logs.pop_back();
            }
            logs.push_front(line);
        }
    }

    pub fn get_logs(&self) -> Vec<String> {
        self.logs
            .lock()
            .map(|l| l.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn reset(&self) {
        self.requests.store(0, Ordering::Relaxed);
        self.kv_deduped.store(0, Ordering::Relaxed);
        self.kv_saved_chars.store(0, Ordering::Relaxed);
        self.killswitch_aborts.store(0, Ordering::Relaxed);
        self.loop_breaks.store(0, Ordering::Relaxed);
        self.ram_hits.store(0, Ordering::Relaxed);
        self.exact_cache_hits.store(0, Ordering::Relaxed);
        self.repo_map_injects.store(0, Ordering::Relaxed);
        self.moe_warmups.store(0, Ordering::Relaxed);
        self.saved_ms.store(0, Ordering::Relaxed);
        self.log("SpecMux", "Counters reset");
    }
}
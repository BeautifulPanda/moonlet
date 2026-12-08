use std::collections::VecDeque;
use std::sync::Mutex;

use windows::Win32::Foundation::{ERROR_SUCCESS, HWND, LPARAM, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Diagnostics::Etw::{
    CONTROLTRACE_HANDLE, ControlTraceW, EVENT_CONTROL_CODE_ENABLE_PROVIDER, EVENT_RECORD,
    EVENT_TRACE_CONTROL_FLUSH, EVENT_TRACE_CONTROL_STOP, EVENT_TRACE_LOGFILEW,
    EVENT_TRACE_PROPERTIES, EVENT_TRACE_REAL_TIME_MODE, EnableTraceEx2, OpenTraceW,
    PROCESS_TRACE_MODE_EVENT_RECORD, PROCESS_TRACE_MODE_REAL_TIME, PROCESSTRACE_HANDLE,
    ProcessTrace, StartTraceW, WNODE_FLAG_TRACED_GUID,
};
use windows::Win32::System::Performance::QueryPerformanceFrequency;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, IsWindow, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_COPYDATA,
};
use windows::core::{GUID, PCWSTR, PWSTR, w};

pub const PROTOCOL: u32 = 2;
pub const REPORT_TAG: usize = 0x4D4C_4701;
pub const WM_GAME_PID: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 11;
pub const PANEL_CLASS: PCWSTR = w!("MoonletGames");
pub const PANEL_TITLE: PCWSTR = w!("Moonlet games");

const SESSION: PCWSTR = w!("MoonletGames");

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Report {
    pub protocol: u32,
    pub pid: u32,
    pub fps: u32,
    pub average_x10: u32,
    pub low_x10: u32,
    pub server: [u8; 16],
    pub server_v6: u32,
    pub server_port: u32,
}

pub const NO_FRAMES: u32 = u32::MAX;

const DXGI: GUID = GUID::from_u128(0xCA11C036_0102_4A2D_A6AD_F03CFED5D3C9);
const D3D9: GUID = GUID::from_u128(0x783ACA0A_790E_4D7F_8451_AA850511C6B9);
const NETWORK: GUID = GUID::from_u128(0x7DD42A49_5329_4832_8DFD_43D979153A88);

#[derive(Default)]
struct Inbox {
    frames: Vec<(u32, i64)>,
    sends: Vec<(u32, bool, [u8; 16], u16)>,
}

static INBOX: Mutex<Option<Inbox>> = Mutex::new(None);

unsafe extern "system" fn on_event(record: *mut EVENT_RECORD) {
    let r = unsafe { &*record };
    let h = &r.EventHeader;
    let id = h.EventDescriptor.Id;
    let frame = (h.ProviderId == DXGI && id == 42) || (h.ProviderId == D3D9 && id == 1);
    if frame {
        let mut inbox = INBOX.lock().unwrap_or_else(|e| e.into_inner());
        inbox
            .get_or_insert_with(Default::default)
            .frames
            .push((h.ProcessId, h.TimeStamp));
        return;
    }
    if h.ProviderId != NETWORK {
        return;
    }
    let (udp, len) = match id {
        10 => (false, 4),
        26 => (false, 16),
        42 => (true, 4),
        58 => (true, 16),
        _ => return,
    };
    if r.UserData.is_null() {
        return;
    }
    let data =
        unsafe { std::slice::from_raw_parts(r.UserData as *const u8, r.UserDataLength as usize) };
    let port_at = 8 + 2 * len;
    if data.len() < port_at + 2 {
        return;
    }
    let pid = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
    let mut addr = [0u8; 16];
    addr[..len].copy_from_slice(&data[8..8 + len]);
    let port = u16::from_be_bytes([data[port_at], data[port_at + 1]]);
    let mut inbox = INBOX.lock().unwrap_or_else(|e| e.into_inner());
    let inbox = inbox.get_or_insert_with(Default::default);
    if inbox.sends.len() < 20_000 {
        inbox.sends.push((pid, udp, addr, port));
    }
}

fn properties() -> Vec<u64> {
    let bytes = size_of::<EVENT_TRACE_PROPERTIES>() + 256;
    let mut buffer = vec![0u64; bytes / 8 + 1];
    let p = buffer.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES;
    unsafe {
        (*p).Wnode.BufferSize = bytes as u32;
        (*p).Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        (*p).Wnode.ClientContext = 1;
        (*p).LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
        (*p).BufferSize = 8;
        (*p).MinimumBuffers = 4;
        (*p).MaximumBuffers = 32;
        (*p).FlushTimer = 1;
        (*p).LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
    }
    buffer
}

fn control(handle: u64, code: windows::Win32::System::Diagnostics::Etw::EVENT_TRACE_CONTROL) {
    let mut buffer = properties();
    unsafe {
        let _ = ControlTraceW(
            CONTROLTRACE_HANDLE { Value: handle },
            if handle == 0 { SESSION } else { PCWSTR::null() },
            buffer.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES,
            code,
        );
    }
}

fn start_trace() -> Option<u64> {
    control(0, EVENT_TRACE_CONTROL_STOP);
    let mut buffer = properties();
    let mut handle = CONTROLTRACE_HANDLE::default();
    let started = unsafe {
        StartTraceW(
            &mut handle,
            SESSION,
            buffer.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES,
        )
    };
    if started != ERROR_SUCCESS {
        return None;
    }
    for (guid, keywords) in [(DXGI, u64::MAX), (D3D9, u64::MAX), (NETWORK, 0x30)] {
        unsafe {
            let _ = EnableTraceEx2(
                handle,
                &guid,
                EVENT_CONTROL_CODE_ENABLE_PROVIDER.0,
                4,
                keywords,
                0,
                0,
                None,
            );
        }
    }
    let mut name: Vec<u16> = "MoonletGames\0".encode_utf16().collect();
    let mut logfile = EVENT_TRACE_LOGFILEW {
        LoggerName: PWSTR(name.as_mut_ptr()),
        ..Default::default()
    };
    logfile.Anonymous1.ProcessTraceMode =
        PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
    logfile.Anonymous2.EventRecordCallback = Some(on_event);
    let trace = unsafe { OpenTraceW(&mut logfile) };
    if trace.Value == u64::MAX {
        control(handle.Value, EVENT_TRACE_CONTROL_STOP);
        return None;
    }
    let value = trace.Value;
    std::thread::spawn(move || unsafe {
        let _ = ProcessTrace(&[PROCESSTRACE_HANDLE { Value: value }], None, None);
    });
    Some(handle.Value)
}

pub struct Frames {
    freq: i64,
    recent: VecDeque<i64>,
    histogram: Vec<u32>,
    count: u64,
    busy: i64,
    last: Option<i64>,
}

const BUCKET_US: i64 = 250;
const BUCKETS: usize = 1000;

impl Frames {
    pub fn new(freq: i64) -> Self {
        Self {
            freq: freq.max(1),
            recent: VecDeque::new(),
            histogram: vec![0; BUCKETS],
            count: 0,
            busy: 0,
            last: None,
        }
    }

    pub fn push(&mut self, t: i64) {
        if let Some(last) = self.last {
            if t <= last {
                return;
            }
            let gap = t - last;
            if gap < self.freq {
                self.busy += gap;
                let us = gap * 1_000_000 / self.freq;
                let bucket = ((us / BUCKET_US) as usize).min(BUCKETS - 1);
                self.histogram[bucket] += 1;
                self.count += 1;
            }
        }
        self.last = Some(t);
        self.recent.push_back(t);
        while self.recent.front().is_some_and(|&f| t - f > 2 * self.freq) {
            self.recent.pop_front();
        }
    }

    pub fn fps(&self) -> u32 {
        let Some(&last) = self.recent.back() else {
            return NO_FRAMES;
        };
        self.recent
            .iter()
            .filter(|&&t| last - t < self.freq)
            .count() as u32
    }

    pub fn average_x10(&self) -> u32 {
        if self.busy <= 0 {
            return 0;
        }
        (self.count as i64 * 10 * self.freq / self.busy) as u32
    }

    pub fn low_x10(&self) -> u32 {
        if self.count == 0 {
            return 0;
        }
        let threshold = self.count.div_ceil(100);
        let mut seen = 0u64;
        for (bucket, &n) in self.histogram.iter().enumerate().rev() {
            seen += n as u64;
            if seen >= threshold {
                let us = bucket as i64 * BUCKET_US + BUCKET_US / 2;
                return (10_000_000 / us) as u32;
            }
        }
        0
    }
}

type Endpoint = (bool, [u8; 16], u16);

#[derive(Default)]
pub struct Traffic {
    counts: Vec<(Endpoint, u32)>,
    chosen: Option<Endpoint>,
}

impl Traffic {
    pub fn add(&mut self, udp: bool, addr: [u8; 16], port: u16) {
        if !worth(udp, &addr, port) {
            return;
        }
        let key = (udp, addr, port);
        if let Some((_, n)) = self.counts.iter_mut().find(|(k, _)| *k == key) {
            *n += 1;
        } else if self.counts.len() < 64 {
            self.counts.push((key, 1));
        }
    }

    pub fn top(&mut self) -> Option<([u8; 16], u16)> {
        let best = self
            .counts
            .iter()
            .max_by_key(|((udp, _, _), n)| (*udp, *n))
            .copied();
        let held = self
            .chosen
            .and_then(|c| self.counts.iter().find(|(k, _)| *k == c).copied());
        let pick = match (held, best) {
            (Some((key, n)), Some((best_key, best_n)))
                if best_key.0 == key.0 && best_n <= n.saturating_mul(2) =>
            {
                Some(key)
            }
            (_, Some((best_key, _))) => Some(best_key),
            (held, None) => held.map(|(k, _)| k),
        };
        self.chosen = pick;
        pick.map(|(_, addr, port)| (addr, port))
    }

    pub fn decay(&mut self) {
        for (_, n) in &mut self.counts {
            *n /= 2;
        }
        self.counts.retain(|(_, n)| *n > 0);
    }
}

fn is_v6(addr: &[u8; 16]) -> bool {
    addr[4..].iter().any(|&b| b != 0)
}

fn worth(udp: bool, addr: &[u8; 16], port: u16) -> bool {
    if matches!(port, 53 | 5353 | 1900 | 5355 | 137 | 138) {
        return false;
    }
    let _ = udp;
    if matches!(port, 80 | 443) {
        return false;
    }
    if is_v6(addr) {
        let loopback = addr[..15].iter().all(|&b| b == 0) && addr[15] == 1;
        return !loopback && addr[0] != 0xFF && !(addr[0] == 0xFE && addr[1] & 0xC0 == 0x80);
    }
    !(addr[0] == 127 || addr[0] == 0 || (224..=255).contains(&addr[0]))
}

pub fn run() {
    let mut panel = HWND::default();
    for _ in 0..40 {
        panel = unsafe { FindWindowW(PANEL_CLASS, PANEL_TITLE) }.unwrap_or_default();
        if !panel.is_invalid() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    if panel.is_invalid() {
        return;
    }
    let Some(session) = start_trace() else {
        return;
    };
    let mut freq = 0i64;
    unsafe {
        let _ = QueryPerformanceFrequency(&mut freq);
    }

    let mut game = 0u32;
    let mut frames = Frames::new(freq);
    let mut traffic = Traffic::default();
    let mut idle = 0;
    let mut tick = 0u32;
    loop {
        std::thread::sleep(std::time::Duration::from_millis(250));
        tick += 1;
        if !unsafe { IsWindow(Some(panel)) }.as_bool() {
            break;
        }
        control(session, EVENT_TRACE_CONTROL_FLUSH);
        let inbox = INBOX
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .unwrap_or_default();
        let pid = ask_pid(panel);
        if pid == 0 {
            idle += 1;
            if idle > 40 {
                break;
            }
            continue;
        }
        idle = 0;
        if pid != game {
            game = pid;
            frames = Frames::new(freq);
            traffic = Traffic::default();
        }
        for (p, t) in inbox.frames {
            if p == game {
                frames.push(t);
            }
        }
        for (p, udp, addr, port) in inbox.sends {
            if p == game {
                traffic.add(udp, addr, port);
            }
        }
        if tick.is_multiple_of(20) {
            traffic.decay();
        }
        let (server, port) = traffic.top().unwrap_or(([0; 16], 0));
        let report = Report {
            protocol: PROTOCOL,
            pid: game,
            fps: frames.fps(),
            average_x10: frames.average_x10(),
            low_x10: frames.low_x10(),
            server,
            server_v6: is_v6(&server) as u32,
            server_port: port as u32,
        };
        send(panel, &report);
    }
    control(session, EVENT_TRACE_CONTROL_STOP);
}

fn ask_pid(panel: HWND) -> u32 {
    let mut result = 0usize;
    let ok = unsafe {
        SendMessageTimeoutW(
            panel,
            WM_GAME_PID,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            500,
            Some(&mut result),
        )
    };
    if ok.0 == 0 { 0 } else { result as u32 }
}

fn send(panel: HWND, report: &Report) {
    let data = COPYDATASTRUCT {
        dwData: REPORT_TAG,
        cbData: size_of::<Report>() as u32,
        lpData: report as *const Report as *mut core::ffi::c_void,
    };
    unsafe {
        let _ = SendMessageTimeoutW(
            panel,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&data as *const COPYDATASTRUCT as isize),
            SMTO_ABORTIFHUNG,
            500,
            None,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_fps_average_and_low() {
        let mut f = Frames::new(1000);
        let mut t = 0;
        for i in 0..120 {
            t += if i == 60 { 100 } else { 17 };
            f.push(t);
        }
        assert!((57..=60).contains(&f.fps()));
        assert!(
            (550..=600).contains(&f.average_x10()),
            "{}",
            f.average_x10()
        );
        assert!((560..=600).contains(&f.low_x10()), "{}", f.low_x10());
        f.push(t + 5000);
        assert!((550..=600).contains(&f.average_x10()));
        assert_eq!(Frames::new(1000).fps(), NO_FRAMES);
    }

    #[test]
    fn finds_the_game_server() {
        let mut traffic = Traffic::default();
        let server = [128, 116, 21, 33, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let local = [127, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let cdn = [13, 32, 121, 127, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        for _ in 0..100 {
            traffic.add(true, local, 55653);
            traffic.add(true, server, 51325);
            traffic.add(false, cdn, 443);
        }
        for _ in 0..500 {
            traffic.add(true, cdn, 443);
        }
        assert_eq!(traffic.top(), Some((server, 51325)));
        assert!(Traffic::default().top().is_none());
        let other = [10, 0, 0, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        for _ in 0..150 {
            traffic.add(true, other, 9000);
        }
        assert_eq!(traffic.top(), Some((server, 51325)));
        for _ in 0..100 {
            traffic.add(true, other, 9000);
        }
        assert_eq!(traffic.top(), Some((other, 9000)));
    }
}

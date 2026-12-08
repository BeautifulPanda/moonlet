use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::NetworkManagement::IpHelper::{
    ICMP_ECHO_REPLY, IP_OPTION_INFORMATION, IP_SUCCESS, IP_TTL_EXPIRED_TRANSIT, IcmpCloseHandle,
    IcmpCreateFile, IcmpSendEcho,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const WM_GAME_PING: u32 = WM_APP + 12;

const PERIOD: Duration = Duration::from_secs(1);
const SILENT_TRIES: u32 = 2;

#[derive(Default)]
struct Shared {
    target: Option<[u8; 4]>,
    result: Option<(u32, bool)>,
    loss: Option<u32>,
}

const LOSS_WINDOW: usize = 20;
const LOSS_MIN: usize = 5;

pub fn loss_percent(history: &VecDeque<bool>) -> Option<u32> {
    if history.len() < LOSS_MIN {
        return None;
    }
    let lost = history.iter().filter(|&&ok| !ok).count();
    Some((lost * 100 / history.len()) as u32)
}

pub struct Pinger {
    stop: Arc<AtomicBool>,
    shared: Arc<Mutex<Shared>>,
}

impl Pinger {
    pub fn start(panel: HWND, fixed: Option<[u8; 4]>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Mutex::new(Shared::default()));
        let (thread_stop, thread_shared) = (stop.clone(), shared.clone());
        let panel = panel.0 as isize;
        std::thread::spawn(move || {
            worker(HWND(panel as *mut _), fixed, &thread_stop, &thread_shared)
        });
        Self { stop, shared }
    }

    pub fn set_target(&self, target: Option<[u8; 4]>) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.target = target;
        }
    }

    pub fn result(&self) -> (Option<(u32, bool)>, Option<u32>) {
        self.shared
            .lock()
            .map_or((None, None), |s| (s.result, s.loss))
    }
}

impl Drop for Pinger {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

pub fn parse_ipv4(text: &str) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut parts = text.trim().split('.');
    for byte in &mut out {
        *byte = parts.next()?.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

struct Icmp(HANDLE);

impl Drop for Icmp {
    fn drop(&mut self) {
        unsafe {
            let _ = IcmpCloseHandle(self.0);
        }
    }
}

fn echo(icmp: &Icmp, to: [u8; 4], ttl: u8, timeout_ms: u32) -> Option<([u8; 4], bool, u32)> {
    let data = [0x4Du8; 32];
    let mut reply = [0u64; 16];
    let options = IP_OPTION_INFORMATION {
        Ttl: ttl,
        ..Default::default()
    };
    let count = unsafe {
        IcmpSendEcho(
            icmp.0,
            u32::from_le_bytes(to),
            data.as_ptr().cast(),
            data.len() as u16,
            Some(&options),
            reply.as_mut_ptr().cast(),
            size_of_val(&reply) as u32,
            timeout_ms,
        )
    };
    if count == 0 {
        return None;
    }
    let reply = unsafe { &*(reply.as_ptr() as *const ICMP_ECHO_REPLY) };
    let from = reply.Address.to_le_bytes();
    match reply.Status {
        IP_SUCCESS => Some((from, true, reply.RoundTripTime)),
        IP_TTL_EXPIRED_TRANSIT => Some((from, false, reply.RoundTripTime)),
        _ => None,
    }
}

fn last_hop(icmp: &Icmp, to: [u8; 4], stop: &AtomicBool) -> Option<[u8; 4]> {
    let mut last = None;
    let mut silent = 0;
    for ttl in 1..=30u8 {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        match echo(icmp, to, ttl, 700) {
            Some((_, true, _)) => return Some(to),
            Some((from, false, _)) => {
                last = Some((ttl, from));
                silent = 0;
            }
            None => {
                silent += 1;
                if silent >= 6 && last.is_some() {
                    break;
                }
            }
        }
    }
    last.and_then(|(ttl, addr)| useful_hop(ttl, addr).then_some(addr))
}

pub fn useful_hop(ttl: u8, addr: [u8; 4]) -> bool {
    let private = addr[0] == 10
        || (addr[0] == 172 && (16..=31).contains(&addr[1]))
        || (addr[0] == 192 && addr[1] == 168)
        || (addr[0] == 100 && (64..=127).contains(&addr[1]))
        || addr[0] == 127
        || (addr[0] == 169 && addr[1] == 254);
    ttl >= 4 && !private
}

const RETRACE: Duration = Duration::from_secs(60);

fn worker(panel: HWND, fixed: Option<[u8; 4]>, stop: &AtomicBool, shared: &Mutex<Shared>) {
    let Ok(handle) = (unsafe { IcmpCreateFile() }) else {
        return;
    };
    let icmp = Icmp(handle);
    let mut current: Option<[u8; 4]> = None;
    let mut silent = 0;
    let mut hop: Option<[u8; 4]> = None;
    let mut history: VecDeque<bool> = VecDeque::with_capacity(LOSS_WINDOW + 1);
    let mut no_route_until: Option<std::time::Instant> = None;
    while !stop.load(Ordering::Relaxed) {
        let target = shared.lock().ok().and_then(|s| s.target);
        if target != current {
            current = target;
            silent = 0;
            hop = None;
            history.clear();
            no_route_until = None;
        }
        let waiting = no_route_until.is_some_and(|t| std::time::Instant::now() < t);
        let mut counted = true;
        let result = match (current, hop) {
            (Some(_), Some(hop)) => echo(&icmp, hop, 128, 1000).map(|(_, _, ms)| (ms, true)),
            (Some(server), None) if silent < SILENT_TRIES => match echo(&icmp, server, 128, 700) {
                Some((_, true, ms)) => {
                    silent = 0;
                    Some((ms, false))
                }
                _ => {
                    silent += 1;
                    counted = false;
                    None
                }
            },
            (Some(server), None) => match fixed {
                Some(fixed) => echo(&icmp, fixed, 128, 1000).map(|(_, _, ms)| (ms, false)),
                None if waiting => {
                    counted = false;
                    None
                }
                None => {
                    counted = false;
                    history.clear();
                    hop = last_hop(&icmp, server, stop);
                    if hop.is_none() {
                        no_route_until = Some(std::time::Instant::now() + RETRACE);
                    }
                    None
                }
            },
            (None, _) => match fixed {
                Some(fixed) => echo(&icmp, fixed, 128, 1000).map(|(_, _, ms)| (ms, false)),
                None => {
                    counted = false;
                    None
                }
            },
        };
        if counted {
            history.push_back(result.is_some());
            while history.len() > LOSS_WINDOW {
                history.pop_front();
            }
        }
        let loss = loss_percent(&history);
        let changed = shared.lock().is_ok_and(|mut s| {
            let recent_ok = history.iter().rev().take(3).any(|&ok| ok);
            let new = result.or(if recent_ok || !counted {
                s.result
            } else {
                None
            });
            let changed = s.result != new || s.loss != loss;
            s.result = new;
            s.loss = loss;
            changed
        });
        if changed {
            unsafe {
                let _ = PostMessageW(Some(panel), WM_GAME_PING, WPARAM(0), LPARAM(0));
            }
        }
        for _ in 0..(PERIOD.as_millis() / 100) {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hops_near_home_are_not_used() {
        assert!(!useful_hop(3, [88, 214, 127, 44]));
        assert!(!useful_hop(6, [100, 72, 0, 2]));
        assert!(!useful_hop(5, [192, 168, 0, 1]));
        assert!(useful_hop(8, [129, 250, 6, 59]));
    }

    #[test]
    fn counts_loss() {
        let mut h: VecDeque<bool> = VecDeque::new();
        h.extend([true, true, true, true]);
        assert_eq!(loss_percent(&h), None);
        h.extend([false]);
        assert_eq!(loss_percent(&h), Some(20));
        h.extend([true; 15]);
        assert_eq!(loss_percent(&h), Some(5));
    }

    #[test]
    fn parses_ipv4_only() {
        assert_eq!(parse_ipv4(" 8.8.8.8 "), Some([8, 8, 8, 8]));
        assert_eq!(parse_ipv4("128.116.21.33"), Some([128, 116, 21, 33]));
        assert_eq!(parse_ipv4("256.1.1.1"), None);
        assert_eq!(parse_ipv4("1.2.3"), None);
        assert_eq!(parse_ipv4("1.2.3.4.5"), None);
        assert_eq!(parse_ipv4("mc.example.org"), None);
        assert_eq!(parse_ipv4(""), None);
    }

    #[test]
    #[ignore]
    fn ping_live() {
        let icmp = Icmp(unsafe { IcmpCreateFile() }.unwrap());
        let reply = echo(&icmp, [8, 8, 8, 8], 128, 1000);
        println!("8.8.8.8: {reply:?}");
        let stop = AtomicBool::new(false);
        println!(
            "hop before 128.116.21.33: {:?}",
            last_hop(&icmp, [128, 116, 21, 33], &stop)
        );
        println!(
            "hop before 128.116.44.33: {:?}",
            last_hop(&icmp, [128, 116, 44, 33], &stop)
        );
    }
}

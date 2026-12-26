//! 局中读内存：按「当前对手名字」在客户端内存里定位其账号(Toon)记录，取出 uid。
//! 结构（实测）：名字串前 56 字节处是 24 字节的 toon 记录
//!   +0 region=5 / +4 'S2' / +8 subregion=1 / +12 0 / +16 uid(u64)
//! 名字串本身是 UTF-8，客户端会在后面追加 "#数字" 做区分。
//! 只读（ReadProcessMemory），不写入、不注入、不改任何游戏状态。

use std::mem::zeroed;
use std::sync::{Arc, Mutex};

use winapi::shared::minwindef::{DWORD, FALSE};
use winapi::um::handleapi::CloseHandle;
use winapi::um::memoryapi::{ReadProcessMemory, VirtualQueryEx};
use winapi::um::processthreadsapi::OpenProcess;
use winapi::um::tlhelp32::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use winapi::um::winnt::{
    MEMORY_BASIC_INFORMATION, MEM_COMMIT, PAGE_GUARD, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
};

pub fn find_pid(exe_name: &str) -> Option<u32> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap as isize == -1 {
            return None;
        }
        let mut pe: PROCESSENTRY32W = zeroed();
        pe.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as DWORD;
        let mut pid = None;
        if Process32FirstW(snap, &mut pe) != 0 {
            loop {
                let end = pe.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
                let name = String::from_utf16_lossy(&pe.szExeFile[..end]);
                if name.eq_ignore_ascii_case(exe_name) {
                    pid = Some(pe.th32ProcessID);
                    break;
                }
                if Process32NextW(snap, &mut pe) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
        pid
    }
}

fn readable(protect: DWORD) -> bool {
    let p = protect & 0xFF;
    matches!(p, 0x02 | 0x04 | 0x08 | 0x20 | 0x40 | 0x80) && protect & PAGE_GUARD == 0
}

/// 扫描进程内存，找这些名字对应的账号 uid
pub fn find_name_uids(pid: u32, names: &[String]) -> Vec<(String, u32)> {
    let needles: Vec<(String, Vec<u8>)> = names
        .iter()
        .filter(|n| n.len() >= 2)
        .map(|n| (n.clone(), n.as_bytes().to_vec()))
        .collect();
    if needles.is_empty() {
        return Vec::new();
    }
    // 地址空间切成 4 段并行扫，约 2~3 秒
    let mut handles = Vec::new();
    let out: Arc<Mutex<Vec<(String, u32)>>> = Arc::new(Mutex::new(Vec::new()));
    const SPAN: usize = 0x7FFF_0000_0000;
    let step = SPAN / 4;
    for k in 0..4 {
        let start = k * step;
        let end = if k == 3 { 0x7FFF_FFFE_FFFF } else { (k + 1) * step };
        let needles = needles.clone();
        let out = out.clone();
        handles.push(std::thread::spawn(move || {
            let found = scan_range(pid, start, end, &needles);
            if !found.is_empty() {
                out.lock().unwrap().extend(found);
            }
        }));
    }
    for h in handles {
        let _ = h.join();
    }
    let res = out.lock().unwrap().clone();
    res
}

fn scan_range(pid: u32, start: usize, end: usize, needles: &[(String, Vec<u8>)]) -> Vec<(String, u32)> {
    let mut out: Vec<(String, u32)> = Vec::new();
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, FALSE, pid);
        if h.is_null() {
            return out;
        }
        let mut addr = start;
        let mut mbi: MEMORY_BASIC_INFORMATION = zeroed();
        let chunk: usize = 4 << 20;
        let max_needle = needles.iter().map(|(_, b)| b.len()).max().unwrap_or(0);
        let overlap = max_needle + 72;
        let mut buf = vec![0u8; chunk];
        while addr < end {
            let got = VirtualQueryEx(
                h,
                addr as *const _,
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            );
            if got == 0 {
                break;
            }
            let base = mbi.BaseAddress as usize;
            let size = mbi.RegionSize;
            if mbi.State == MEM_COMMIT && readable(mbi.Protect) && size <= 0x2000_0000 {
                let mut off = 0usize;
                while off < size {
                    let ln = chunk.min(size - off);
                    let mut read: usize = 0;
                    let ok = ReadProcessMemory(
                        h,
                        (base + off) as *const _,
                        buf.as_mut_ptr() as *mut _,
                        ln,
                        &mut read,
                    );
                    if ok != 0 && read > 0 {
                        let data = &buf[..read];
                        for (name, needle) in needles {
                            let mut st = 0usize;
                            while let Some(i) = find(&data[st..], needle).map(|x| x + st) {
                                if let Some(uid) = uid_before_name(data, i, needle.len()) {
                                    out.push((name.clone(), uid));
                                }
                                st = i + 1;
                                if st >= data.len() {
                                    break;
                                }
                            }
                        }
                    }
                    if off + ln >= size {
                        break;
                    }
                    let step = ln.saturating_sub(overlap).max(1);
                    off += step;
                }
            }
            addr = match base.checked_add(size) {
                Some(next) if next > addr => next,
                _ => addr.saturating_add(0x1000),
            };
        }
        CloseHandle(h);
    }
    out
}

/// 校验命中点：名字后必须是 '#' 或 '\0'（防止名字是别人的前缀），
/// 并在名字前 40~72 字节内找 toon 记录头（含 program id 'S2'），取其 uid。
/// 不写死 region/subregion，其他区服也能用。
fn uid_before_name(data: &[u8], i: usize, len: usize) -> Option<u32> {
    let next = *data.get(i + len)?;
    if next != b'#' && next != 0 {
        return None;
    }
    if i < 40 {
        return None;
    }
    let lo = i.saturating_sub(72);
    let hi = i - 40;
    let mut best: Option<usize> = None;
    let mut p = lo;
    while p <= hi {
        // 记录头：+4 处是 'S2'，+12 处保留为 0
        if data[p + 4..p + 8] == [0x32, 0x53, 0x00, 0x00] && data[p + 12..p + 16] == [0, 0, 0, 0] {
            best = Some(p); // 取离名字最近的
        }
        p += 1;
    }
    let p = best?;
    let mut u = [0u8; 8];
    u.copy_from_slice(&data[p + 16..p + 24]);
    let uid = u64::from_le_bytes(u);
    if uid > 1000 && uid < u32::MAX as u64 {
        Some(uid as u32)
    } else {
        None
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    let first = needle[0];
    let mut i = 0;
    while i + needle.len() <= hay.len() {
        if hay[i] == first && &hay[i..i + needle.len()] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

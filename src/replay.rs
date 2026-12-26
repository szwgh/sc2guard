//! 录像解析：从 .SC2Replay 的 replay.details 中取出每个玩家的名字/种族/账号(Toon)
//! 位流解码逻辑移植自 sc2reader 的 BitPackedDecoder。

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::mpq::Mpq;

const LO_MASKS: [u8; 9] = [0x00, 0x01, 0x03, 0x07, 0x0F, 0x1F, 0x3F, 0x7F, 0xFF];

struct ByteDecoder<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ByteDecoder<'a> {
    fn new(data: &'a [u8]) -> Self {
        ByteDecoder { data, pos: 0 }
    }
    fn left(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }
    fn read_u8(&mut self) -> u8 {
        if self.pos >= self.data.len() {
            return 0;
        }
        let v = self.data[self.pos];
        self.pos += 1;
        v
    }
    fn read_bytes(&mut self, n: usize) -> Vec<u8> {
        let n = n.min(self.left());
        let v = self.data[self.pos..self.pos + n].to_vec();
        self.pos += n;
        v
    }
    fn read_u16(&mut self) -> u16 {
        let b = self.read_bytes(2);
        if b.len() < 2 {
            return 0;
        }
        u16::from_be_bytes([b[0], b[1]])
    }
    fn read_u32(&mut self) -> u32 {
        let b = self.read_bytes(4);
        if b.len() < 4 {
            return 0;
        }
        u32::from_be_bytes([b[0], b[1], b[2], b[3]])
    }
}

struct BitPacked<'a> {
    buf: ByteDecoder<'a>,
    bit_shift: u8,
    next_byte: u8,
}

#[derive(Debug, Clone)]
enum Val {
    Array(Vec<Val>),
    Bits(u64),
    Blob(Vec<u8>),
    Struct(Vec<(i64, Val)>),
    Int(i64),
}

impl<'a> BitPacked<'a> {
    fn new(data: &'a [u8]) -> Self {
        BitPacked {
            buf: ByteDecoder::new(data),
            bit_shift: 0,
            next_byte: 0,
        }
    }

    fn byte_align(&mut self) {
        self.bit_shift = 0;
        self.next_byte = 0;
    }

    fn read_uint8(&mut self) -> u8 {
        let data = self.buf.read_u8();
        if self.bit_shift != 0 {
            let shift = self.bit_shift as usize;
            let hi_bits = self.next_byte & !LO_MASKS[shift];
            let lo_bits = data & LO_MASKS[shift];
            self.next_byte = data;
            return hi_bits | lo_bits;
        }
        data
    }

    fn read_bits(&mut self, count: u32) -> u64 {
        let mut result: u64 = 0;
        let mut bits = count;
        if self.bit_shift != 0 {
            let shift = self.bit_shift as usize;
            let bits_left = (8 - shift) as u32;
            if bits_left < bits {
                bits -= bits_left;
                result = ((self.next_byte >> shift) as u64) << bits;
            } else if bits_left > bits {
                self.bit_shift += bits as u8;
                return ((self.next_byte >> shift) & LO_MASKS[bits as usize]) as u64;
            } else {
                self.bit_shift = 0;
                return (self.next_byte >> shift) as u64;
            }
        }
        if bits >= 8 {
            let bytes = bits / 8;
            match bytes {
                1 => {
                    bits -= 8;
                    result |= (self.buf.read_u8() as u64) << bits;
                }
                2 => {
                    bits -= 16;
                    result |= (self.buf.read_u16() as u64) << bits;
                }
                4 => {
                    bits -= 32;
                    result |= (self.buf.read_u32() as u64) << bits;
                }
                _ => {
                    for byte in self.buf.read_bytes(bytes as usize) {
                        bits -= 8;
                        result |= (byte as u64) << bits;
                    }
                }
            }
        }
        if bits != 0 {
            self.next_byte = self.buf.read_u8();
            result |= (self.next_byte & LO_MASKS[bits as usize]) as u64;
        }
        self.bit_shift = bits as u8;
        result
    }

    fn read_vint(&mut self) -> i64 {
        let mut byte = self.buf.read_u8();
        let negative = byte & 1 != 0;
        let mut result: i64 = ((byte & 0x7F) >> 1) as i64;
        let mut bits = 6;
        while byte & 0x80 != 0 {
            byte = self.read_uint8();
            result |= ((byte & 0x7F) as i64) << bits;
            bits += 7;
            if bits > 62 {
                break;
            }
        }
        if negative {
            -result
        } else {
            result
        }
    }

    fn read_val(&mut self, datatype: u8) -> Val {
        match datatype {
            0x00 => {
                let n = self.read_vint().clamp(0, 4096) as usize;
                Val::Array((0..n).map(|_| self.read_struct()).collect())
            }
            0x01 => {
                let bits = self.read_vint().clamp(0, 64) as u32;
                Val::Bits(self.read_bits(bits))
            }
            0x02 => {
                let n = self.read_vint().clamp(0, 1 << 20) as usize;
                Val::Blob(self.buf.read_bytes(n))
            }
            0x03 => {
                let _flag = self.read_vint();
                self.read_struct()
            }
            0x04 => {
                let exists = self.buf.read_u8() != 0;
                if exists {
                    self.read_struct()
                } else {
                    Val::Int(0)
                }
            }
            0x05 => {
                let n = self.read_vint().clamp(0, 4096) as usize;
                let mut items = Vec::with_capacity(n);
                for _ in 0..n {
                    let k = self.read_vint();
                    let v = self.read_struct();
                    items.push((k, v));
                }
                Val::Struct(items)
            }
            0x06 => Val::Int(self.buf.read_u8() as i64),
            0x07 => {
                let b = self.buf.read_bytes(4);
                let mut a = [0u8; 4];
                for (i, x) in b.iter().take(4).enumerate() {
                    a[i] = *x;
                }
                Val::Int(u32::from_be_bytes(a) as i64)
            }
            0x08 => {
                let hi = self.buf.read_u32() as u64;
                let lo = self.buf.read_u32() as u64;
                Val::Int(((hi << 32) | lo) as i64)
            }
            0x09 => Val::Int(self.read_vint()),
            _ => Val::Int(0),
        }
    }

    fn read_struct(&mut self) -> Val {
        self.byte_align();
        let datatype = self.buf.read_u8();
        self.read_val(datatype)
    }
}

fn get(v: &Val, key: i64) -> Option<&Val> {
    match v {
        Val::Array(a) => a.get(key as usize),
        Val::Struct(s) => s.iter().find(|(k, _)| *k == key).map(|(_, v)| v),
        _ => None,
    }
}

fn as_u64(v: &Val) -> Option<u64> {
    match v {
        Val::Int(i) => Some(*i as u64),
        Val::Bits(b) => Some(*b),
        Val::Blob(b) if b.len() <= 8 => {
            let mut x: u64 = 0;
            for byte in b {
                x = (x << 8) | *byte as u64;
            }
            Some(x)
        }
        _ => None,
    }
}

fn as_str(v: &Val) -> String {
    match v {
        Val::Blob(b) => String::from_utf8_lossy(b).trim_end_matches('\0').to_string(),
        _ => String::new(),
    }
}

#[derive(Debug, Clone)]
pub struct ReplayPlayer {
    pub name: String,
    pub race: String,
    pub uid: Option<u32>,
    /// 2 = 人类玩家，3 = 电脑/AI
    pub control: u8,
    /// 队伍编号（合作任务两人同队）
    pub team_id: u8,
    /// 0 = 参战玩家，非 0 = 观察者
    pub observe: u8,
    /// 0 = 未知，1 = 胜，2 = 负，3 = 平
    pub result: u8,
}

#[derive(Debug, Clone)]
pub struct Details {
    pub map: String,
    pub is_blizzard_map: bool,
    pub players: Vec<ReplayPlayer>,
}

pub fn parse_details(path: &Path) -> Result<Details, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("读取录像失败: {}", e))?;
    let mpq = Mpq::open(bytes)?;
    let data = mpq.read_file("replay.details")?;
    let mut dec = BitPacked::new(&data);
    let root = dec.read_struct();

    let players_val = get(&root, 0).ok_or_else(|| "replay.details 结构异常".to_string())?;
    let map = get(&root, 1).map(as_str).unwrap_or_default();
    let is_blizzard_map = get(&root, 10)
        .and_then(as_u64)
        .map(|v| v != 0)
        .unwrap_or(false);

    let mut players = Vec::new();
    if let Val::Array(list) = players_val {
        for p in list {
            let name = get(p, 0).map(as_str).unwrap_or_default();
            let race = get(p, 2).map(as_str).unwrap_or_default();
            let toon = get(p, 1);
            let uid = toon
                .and_then(|t| get(t, 4))
                .and_then(as_u64)
                .map(|v| v as u32);
            let control = get(p, 4).and_then(as_u64).unwrap_or(0) as u8;
            let team_id = get(p, 5).and_then(as_u64).unwrap_or(0) as u8;
            let observe = get(p, 7).and_then(as_u64).unwrap_or(0) as u8;
            let result = get(p, 8).and_then(as_u64).unwrap_or(0) as u8;
            if !name.is_empty() {
                players.push(ReplayPlayer {
                    name,
                    race,
                    uid,
                    control,
                    team_id,
                    observe,
                    result,
                });
            }
        }
    }
    if players.is_empty() {
        return Err("录像里没有玩家信息".to_string());
    }
    Ok(Details {
        map,
        is_blizzard_map,
        players,
    })
}

/// 从录像路径里推出自己的账号 uid。
/// 路径形如 ...\StarCraft II\Accounts\<账号>\5-S2-1-148047\Replays\...\x.SC2Replay
/// 其中 5-S2-1-148047 = region-program-subregion-uid
pub fn account_uid_from_path(p: &Path) -> Option<u32> {
    for c in p.components() {
        let s = c.as_os_str().to_string_lossy();
        let parts: Vec<&str> = s.split('-').collect();
        if parts.len() == 4 && parts[1].eq_ignore_ascii_case("S2") {
            if let Ok(uid) = parts[3].parse::<u32>() {
                return Some(uid);
            }
        }
    }
    None
}

fn replay_root() -> Option<PathBuf> {
    let docs = std::env::var("USERPROFILE").ok()?;
    Some(
        PathBuf::from(docs)
            .join("Documents")
            .join("StarCraft II")
            .join("Accounts"),
    )
}

/// 找到最近修改的 .SC2Replay（在 文档\StarCraft II\Accounts\*\*\Replays 下递归查）
pub fn latest_replay() -> Option<(PathBuf, SystemTime)> {
    let root = replay_root()?;
    let mut best: Option<(PathBuf, SystemTime)> = None;
    walk(&root, 0, &mut best);
    best
}

/// 枚举本地所有 .SC2Replay 文件（用于建立历史交手战绩表）
pub fn all_replays() -> Vec<PathBuf> {
    let root = match replay_root() {
        Some(r) => r,
        None => return Vec::new(),
    };
    let mut out = Vec::new();
    walk_all(&root, 0, &mut out);
    out
}

fn walk_all(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 6 {
        return;
    }
    let rd = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return,
    };
    for e in rd.flatten() {
        let p = e.path();
        let md = match e.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        if md.is_dir() {
            walk_all(&p, depth + 1, out);
        } else if p.extension().map(|x| x.eq_ignore_ascii_case("SC2Replay")) == Some(true) {
            out.push(p);
        }
    }
}

fn walk(dir: &Path, depth: usize, best: &mut Option<(PathBuf, SystemTime)>) {
    if depth > 6 {
        return;
    }
    let rd = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return,
    };
    for e in rd.flatten() {
        let p = e.path();
        let md = match e.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        if md.is_dir() {
            walk(&p, depth + 1, best);
        } else if p.extension().map(|x| x.eq_ignore_ascii_case("SC2Replay")) == Some(true) {
            let mt = md.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            let better = match best {
                Some((_, bt)) => mt > *bt,
                None => true,
            };
            if better {
                *best = Some((p, mt));
            }
        }
    }
}

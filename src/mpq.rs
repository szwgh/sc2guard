//! 最小 MPQ 读取：只够从 .SC2Replay 里取出 replay.details
//! 参考 mpyq / StormLib 算法，仅处理 SC2 录像实际会用到的情况。

use flate2::read::ZlibDecoder;
use std::io::Read;

const MPQ_FILE_IMPLODE: u32 = 0x0000_0100;
const MPQ_FILE_COMPRESS: u32 = 0x0000_0200;
const MPQ_FILE_ENCRYPTED: u32 = 0x0001_0000;
const MPQ_FILE_SINGLE_UNIT: u32 = 0x0100_0000;
const MPQ_FILE_SECTOR_CRC: u32 = 0x0400_0000;
const MPQ_FILE_EXISTS: u32 = 0x8000_0000;

fn crypt_table() -> &'static [u32; 0x500] {
    static TABLE: std::sync::OnceLock<[u32; 0x500]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = [0u32; 0x500];
        let mut seed: u32 = 0x0010_0001;
        for i in 0..256usize {
            let mut index = i;
            for _ in 0..5 {
                seed = (seed.wrapping_mul(125).wrapping_add(3)) % 0x2AAAAB;
                let temp1 = (seed & 0xFFFF) << 0x10;
                seed = (seed.wrapping_mul(125).wrapping_add(3)) % 0x2AAAAB;
                let temp2 = seed & 0xFFFF;
                table[index] = temp1 | temp2;
                index += 0x100;
            }
        }
        table
    })
}

fn hash_string(s: &str, hash_type: u32) -> u32 {
    let table = crypt_table();
    let mut seed1: u32 = 0x7FED_7FED;
    let mut seed2: u32 = 0xEEEE_EEEE;
    for ch in s.to_uppercase().bytes() {
        let value = table[((hash_type << 8) + ch as u32) as usize];
        seed1 = value ^ seed1.wrapping_add(seed2);
        seed2 = (ch as u32)
            .wrapping_add(seed1)
            .wrapping_add(seed2)
            .wrapping_add(seed2 << 5)
            .wrapping_add(3);
    }
    seed1
}

fn decrypt(data: &mut [u8], key: u32) {
    let table = crypt_table();
    let mut seed1 = key;
    let mut seed2: u32 = 0xEEEE_EEEE;
    for chunk in data.chunks_exact_mut(4) {
        seed2 = seed2.wrapping_add(table[0x400 + (seed1 & 0xFF) as usize]);
        let mut value = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        value ^= seed1.wrapping_add(seed2);
        chunk.copy_from_slice(&value.to_le_bytes());
        seed1 = ((!seed1 << 0x15).wrapping_add(0x1111_1111)) | (seed1 >> 0x0B);
        seed2 = value
            .wrapping_add(seed2)
            .wrapping_add(seed2 << 5)
            .wrapping_add(3);
    }
}

struct HashEntry {
    hash_a: u32,
    hash_b: u32,
    block_index: u32,
}

struct BlockEntry {
    offset: u32,
    archived_size: u32,
    size: u32,
    flags: u32,
}

pub struct Mpq {
    data: Vec<u8>,
    base: usize,
    sector_shift: u16,
    hash: Vec<HashEntry>,
    block: Vec<BlockEntry>,
}

fn rd_u16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn rd_u32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
impl Mpq {
    pub fn open(data: Vec<u8>) -> Result<Mpq, String> {
        if data.len() < 32 {
            return Err("文件太小".to_string());
        }
        let base = if &data[0..4] == b"MPQ\x1a" {
            0usize
        } else if &data[0..4] == b"MPQ\x1b" {
            rd_u32(&data, 8) as usize
        } else {
            return Err("不是 MPQ 文件".to_string());
        };
        if base.checked_add(32).map_or(true, |end| end > data.len())
            || &data[base..base + 4] != b"MPQ\x1a"
        {
            return Err("MPQ 头无效".to_string());
        }
        let h = &data[base..base + 32];
        let sector_shift = rd_u16(h, 14);
        // 实测星际2 录像（formatVersion=3）用的是 32 位表位置，与 mpyq 行为一致
        let hash_pos = rd_u32(h, 16) as usize;
        let block_pos = rd_u32(h, 20) as usize;
        let hash_entries = rd_u32(h, 24) as usize;
        let block_entries = rd_u32(h, 28) as usize;
        if hash_entries == 0 || hash_entries > 100_000 || block_entries > 100_000 {
            return Err("MPQ 表大小异常".to_string());
        }

        let hstart = base.checked_add(hash_pos).ok_or_else(|| "MPQ 表越界".to_string())?;
        let bstart = base.checked_add(block_pos).ok_or_else(|| "MPQ 表越界".to_string())?;
        let hlen = hash_entries.checked_mul(16).ok_or_else(|| "MPQ 表越界".to_string())?;
        let blen = block_entries.checked_mul(16).ok_or_else(|| "MPQ 表越界".to_string())?;
        if hstart.checked_add(hlen).map_or(true, |e| e > data.len())
            || bstart.checked_add(blen).map_or(true, |e| e > data.len())
        {
            return Err("MPQ 表越界".to_string());
        }

        let mut hbuf = data[hstart..hstart + hlen].to_vec();
        decrypt(&mut hbuf, hash_string("(hash table)", 3));
        let mut hash = Vec::with_capacity(hash_entries);
        for i in 0..hash_entries {
            let e = &hbuf[i * 16..i * 16 + 16];
            hash.push(HashEntry {
                hash_a: rd_u32(e, 0),
                hash_b: rd_u32(e, 4),
                block_index: rd_u32(e, 12),
            });
        }

        let mut bbuf = data[bstart..bstart + block_entries * 16].to_vec();
        decrypt(&mut bbuf, hash_string("(block table)", 3));
        let mut block = Vec::with_capacity(block_entries);
        for i in 0..block_entries {
            let e = &bbuf[i * 16..i * 16 + 16];
            block.push(BlockEntry {
                offset: rd_u32(e, 0),
                archived_size: rd_u32(e, 4),
                size: rd_u32(e, 8),
                flags: rd_u32(e, 12),
            });
        }

        Ok(Mpq {
            data,
            base,
            sector_shift,
            hash,
            block,
        })
    }

    fn find_block(&self, name: &str) -> Option<&BlockEntry> {
        let a = hash_string(name, 1);
        let b = hash_string(name, 2);
        self.hash
            .iter()
            .find(|e| e.hash_a == a && e.hash_b == b && e.block_index != 0xFFFF_FFFF)
            .and_then(|e| self.block.get(e.block_index as usize))
    }

    pub fn read_file(&self, name: &str) -> Result<Vec<u8>, String> {
        let be = self.find_block(name).ok_or_else(|| format!("找不到 {}", name))?;
        if be.flags & MPQ_FILE_EXISTS == 0 || be.archived_size == 0 {
            return Err(format!("{} 不存在", name));
        }
        if be.flags & MPQ_FILE_ENCRYPTED != 0 {
            return Err("文件被加密，暂不支持".to_string());
        }
        let start = self
            .base
            .checked_add(be.offset as usize)
            .ok_or_else(|| "文件数据越界".to_string())?;
        let end = start
            .checked_add(be.archived_size as usize)
            .ok_or_else(|| "文件数据越界".to_string())?;
        if end > self.data.len() {
            return Err("文件数据越界".to_string());
        }
        let raw = &self.data[start..end];

        if be.flags & MPQ_FILE_SINGLE_UNIT != 0 {
            let compressed = be.flags & MPQ_FILE_COMPRESS != 0;
            let gained = be.size > be.archived_size;
            if compressed && (gained || be.size == 0) {
                return decompress(raw);
            }
            return Ok(raw.to_vec());
        }

        // 多扇区
        let sector_size = 512usize << self.sector_shift;
        let mut sectors = be.size as usize / sector_size + 1;
        let crc = be.flags & MPQ_FILE_SECTOR_CRC != 0;
        if crc {
            sectors += 1;
        }
        let need = (sectors + 1) * 4;
        if raw.len() < need {
            return Err("扇区表越界".to_string());
        }
        let positions: Vec<u32> = (0..sectors + 1).map(|i| rd_u32(raw, i * 4)).collect();
        let mut out = Vec::with_capacity(be.size as usize);
        let mut left = be.size as usize;
        let count = positions.len() - if crc { 2 } else { 1 };
        for i in 0..count {
            let s = positions[i] as usize;
            let e = positions[i + 1] as usize;
            if s > e || e > raw.len() {
                return Err("扇区偏移无效".to_string());
            }
            let sector = &raw[s..e];
            if be.flags & (MPQ_FILE_COMPRESS | MPQ_FILE_IMPLODE) != 0 && left > sector.len() {
                let d = decompress(sector)?;
                left = left.saturating_sub(d.len());
                out.extend_from_slice(&d);
            } else {
                left = left.saturating_sub(sector.len());
                out.extend_from_slice(sector);
            }
        }
        out.truncate(be.size as usize);
        Ok(out)
    }
}

fn decompress(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.is_empty() {
        return Ok(Vec::new());
    }
    match data[0] {
        0 => Ok(data[1..].to_vec()),
        2 => {
            let mut d = ZlibDecoder::new(&data[1..]);
            let mut out = Vec::new();
            d.read_to_end(&mut out).map_err(|e| format!("zlib 解压失败: {}", e))?;
            Ok(out)
        }
        other => Err(format!("不支持的压缩类型 {}", other)),
    }
}

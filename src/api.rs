//! 读取星际2 官方本地接口 http://127.0.0.1:6119/game
use serde::Deserialize;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

#[derive(Clone, Debug, Deserialize, Default)]
pub struct Player {
    #[serde(default)]
    #[allow(dead_code)]
    pub id: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default, rename = "type")]
    #[allow(dead_code)]
    pub ptype: String,
    #[serde(default)]
    pub race: String,
    #[serde(default)]
    pub result: String,
}

#[derive(Clone, Debug, Deserialize, Default)]
pub struct GameState {
    #[serde(default, rename = "isReplay")]
    pub is_replay: bool,
    #[serde(default, rename = "displayTime")]
    pub display_time: f64,
    #[serde(default)]
    pub players: Vec<Player>,
}

impl GameState {
    /// 对局签名：用于判断是否换了一局
    pub fn signature(&self) -> String {
        let mut parts: Vec<String> = self
            .players
            .iter()
            .map(|p| format!("{}:{}", p.name, p.race))
            .collect();
        parts.sort();
        parts.join("|")
    }
}

pub fn fetch(addr: &str) -> Result<GameState, String> {
    let sa: SocketAddr = addr
        .parse()
        .map_err(|_| format!("接口地址无效: {}", addr))?;
    let mut s = TcpStream::connect_timeout(&sa, Duration::from_millis(500))
        .map_err(|e| format!("未连接星际2 ({})", e))?;
    let _ = s.set_read_timeout(Some(Duration::from_millis(800)));
    let _ = s.set_write_timeout(Some(Duration::from_millis(800)));
    let req = format!(
        "GET /game HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        addr
    );
    s.write_all(req.as_bytes())
        .map_err(|e| format!("请求失败: {}", e))?;
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    loop {
        match s.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if buf.len() > 1 << 20 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let pos = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "响应格式异常".to_string())?;
    let body = &buf[pos + 4..];
    serde_json::from_slice::<GameState>(body).map_err(|e| format!("解析失败: {}", e))
}

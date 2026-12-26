# sc2guard — 星际争霸2 黑名单守护

一个轻量级的 Windows 小工具（Rust + 原生 Win32 API，无额外运行时依赖），用于记录你遇到的疑似作弊/不想再排到的玩家。

**核心特性：只认账号唯一 ID（`toon_uid`），对方改名也能认出来。**

## 功能说明

- **对局检测**：轮询星际争霸2 官方本地接口 `http://127.0.0.1:6119/game`，自动识别对局开始与结束；游戏退出时自动暂停，重开自动恢复。
- **一键标记**：对局中点击「标记当前对手」或按全局热键（默认 `Ctrl+F11`），将对手加入本地黑名单。
- **赛后录像回填**：本局结束后自动解析最新 `.SC2Replay`（内置轻量 MPQ + BitPacked 解码），提取精确的账号 `uid` 并写入黑名单，同时自动学习你自己的账号 `uid` 和游戏名。
- **局中只读内存比对**：开局后只读扫描 `SC2_x64.exe` 内存定位对手的 `toon` 记录与 `uid`，命中黑名单时弹出置顶倒计时提醒窗（右上角浮窗也会显示对手 `uid`）。
- **本地历史战绩与胜率提示**：首次启动（尚无 `stats.json`）时自动扫描本地所有 1v1 `.SC2Replay` 录像生成数据表；之后启动不再重复遍历录像目录，每局结束会自动增量更新，也可以点击界面上的「分析交手数据」按钮手动重建。开局识别对手 `uid` 后在右上角浮窗显示：
  - `本局对手：名-uid（种族）`
  - `历史交手：X 场 · 胜率 Y%（W胜L负）`
  - `种族对抗(XvY)：X 场 · 胜率 Y%（W胜L负）`
- **可选自动投降（默认关闭）**：倒计时结束后通过模拟按键（默认 `F10,N;F10,S`）投降，按 `ESC` 可立即取消。
- **便携与可分享**：配置、黑名单与日志默认保存在 `sc2guard.exe` 同目录（若不可写则回退到 `%APPDATA%\sc2guard\`）。直接把 `blacklist.json` 分享给朋友放到同目录即可共享名单。

## 它做什么 / 不做什么

**做**：
- 读取星际争霸2 官方本地 HTTP 接口
- 只读调用 `ReadProcessMemory` 识别当前对手的 `uid`
- 读取本地 `.SC2Replay` 录像文件用于核对和绑定 `uid`

**不做**：
- 不注入 DLL、不挂钩 API
- 不修改游戏内存或游戏文件
- 不拦截/修改/重放网络包
- 不联网、不上传任何数据

## 使用方法

1. 从 [Releases](../../releases) 下载最新的 `sc2guard-v0.1.0-windows-x64.zip` 并解压到任意可写目录。
2. 运行 `sc2guard.exe`（首次运行会弹出使用须知与免责声明）。
3. 启动星际争霸2 正常进行游戏即可，程序会自动连接并识别你的账号。
4. 快捷键（可在界面中直接修改，失焦自动生效）：
   - 默认标记对手：`CTRL+F11`
   - 默认测试提醒：`CTRL+F12`
   - 提醒弹窗出现时按 `ESC` 取消倒计时

## 配置文件说明

首次运行后会在程序同目录生成 `config.json`（及添加记录后生成 `blacklist.json`、`log.txt`）：

```json
{
  "self_name": "",
  "resign_keys": "F10,N;F10,S",
  "key_delay_ms": 700,
  "countdown_sec": 5,
  "auto_resign": false,
  "api_addr": "127.0.0.1:6119",
  "self_uid": null,
  "mark_hotkey": "CTRL+F11",
  "test_hotkey": "CTRL+F12"
}
```

## 已知限制

- 仅支持 Windows 64 位客户端（`SC2_x64.exe`）。
- 录像目录目前按默认路径 `%USERPROFILE%\Documents\StarCraft II\Accounts` 查找；如果你的「文档」目录被迁移到了其他盘或 OneDrive，赛后录像自动绑定 `uid` 会失效。
- 如果星际2 以管理员权限运行，`sc2guard.exe` 也需要管理员权限才能读取内存。

## 风险提示与免责声明

- 暴雪有反作弊系统（Warden），其判定标准不公开，任何读取进程内存或模拟输入的工具风险都不为零。
- 「自动投降」功能会模拟按键操作游戏，属于自动化操作，可能违反用户协议。该功能**默认关闭**，建议仅使用提醒功能并手动投降。
- 与注入类、宏类软件同时使用会显著放大风险。
- 本项目仅供个人学习与自用参考，使用所产生的一切后果（包括但不限于封号、数据损失等）由使用者自行承担。

## 从源码编译

Windows 本机编译：

```bash
cargo build --release
```

Linux 下交叉编译 Windows x64 版本（需要安装 `mingw-w64` 和 `x86_64-pc-windows-gnu` target）：

```bash
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
```

产物位于 `target/x86_64-pc-windows-gnu/release/sc2guard.exe`。

## 致谢

- MPQ 读取逻辑参考 [mpyq](https://github.com/eagleflo/mpyq) / StormLib。
- `replay.details` 位流解码逻辑参考 [sc2reader](https://github.com/ggtracker/sc2reader)。

## License

[MIT](LICENSE)

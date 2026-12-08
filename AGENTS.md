# BabelSnap 开发与协作约定

## 仓库结构

| 路径 | 职责 |
|---|---|
| `Cargo.toml` | Cargo Workspace 根配置与共享依赖锁版 |
| `crates/bs-core` | 纯领域模型、`ProviderRegistry` 单一事实源、分片算法、长图拼接算法、标注几何、历史策略（**零 UI / 零 OS API / 零网络依赖**） |
| `crates/bs-storage` | 隔离路径解析、JSON 配置与损坏恢复守卫、SQLite FTS5 历史库、结果导出、系统安全密钥库封装 |
| `crates/bs-providers` | 20+ 翻译适配器（含免密直连引擎与签名算法）、云端坐标 OCR、Ollama / LM Studio 发现、`llama-server` 生命周期管理 |
| `crates/bs-ocr` | 本地 RapidOCR 生命周期（按需加载 + 空闲自动卸载）与平台原生 OCR 调度 |
| `crates/bs-docs` | 图片原位译图渲染、Office OpenXML（`docx`/`pptx`/`xlsx`）提取回填、PDF 工作进程桥接 |
| `crates/bs-capture` | 截图会话状态机、长图自动滚轮编排、标注命令栈与轻量化覆盖层绘制 |
| `crates/bs-platform` | 平台能力 Trait 定义与 Windows 主实现（热键、托盘、截屏、滚轮、划词、密钥、原生 OCR） |
| `crates/bs-app` | 主桌面二进制入口、Slint UI 绑定与 `ui/*.slint` 声明式原生界面（零 WebView、零内置 HTTP 服务器） |

## 工程红线

1. **零 WebView 与性能预算**：
   - 严禁引入 WebView2 / Tauri / Electron / 内置 Web 服务器；全部界面用 Slint 原生组件实现。
   - Release 目标：托盘常驻 ≤ 20 MB，主窗口 ≤ 55 MB，唤出 ≤ 80 ms。
   - OCR 与本地翻译模型按需加载；`llama-server` 默认 60s 空闲自动卸载，RapidOCR 默认 120s 空闲自动卸载，并保留手动一键卸载。
2. **严格依赖方向与单一事实源**：
   - `bs-core` 保持纯 Rust 零平台/UI/网络依赖；所有 `provider_key` 能力集中在 `bs-core::registry`，由架构守护测试校验对齐。
3. **密钥与隐私安全**：
   - 凭据经系统安全存储（Windows DPAPI）并与端点绑定持久化，严禁明文写入配置、日志或错误提示。
   - 配置损坏恢复必须锁定受影响翻译模块为“待确认”，防止静默回退到在线服务外发原文。
   - 供应商原始错误体绝不直接透传给 UI，统一映射为安全本地诊断文案。
4. **实验室开关与钩子回收**：
   - 关闭实验室功能开关必须同步隐藏侧栏入口，并彻底注销全局热键/低级鼠标键盘钩子。

## 验证命令（Windows）

```powershell
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

手工试跑请使用隔离目录，避免污染用户正式配置：

```powershell
cargo run --release -p bs-app -- --isolated --data-root .tmp/dev-data
```

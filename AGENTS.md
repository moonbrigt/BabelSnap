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
4. **功能中心开关与钩子回收**：
   - 关闭功能开关必须同步隐藏侧栏入口，并彻底注销全局热键/低级鼠标键盘钩子。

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

## 新功能与回归

- 从 `bs_core::LabsCatalog` 声明分类、顺序、名称、默认值与设置入口，在 `view_model` 中双向映射页面。功能中心、搜索和侧栏读取同一目录。沿用 `labs.json` 的序列化标识。
- 模块启停要验证快捷键冲突、取消、资源释放与重启恢复。使用 `LatestJob` 丢弃被替代的工作，独立文档按各自任务号跟踪。见 [领域规则](docs/domain.md)。
- 原生组件和 `cargo run -p bs-app --example controls` 共用实现，新增控件需在样板和真实窗口验证键盘、焦点、禁用、缩放和中英文。
- 涉及语言、分片、提取、OCR 或回填的改动随附固定样本及相邻反例。运行 `python -B -m unittest discover -s quality -v` 检查评测工具，语义评分必须另行审校。

## 分支与发布流程

- 仓库长期仅维护两个分支：`main`（稳定发布版）与 `dev`（唯一开发分支），不再长期保留临时 `codex/*` 分支。
- 日常开发与修复推送到 `dev` 分支（触发 `Rust CI`）；确认无误后发起 `dev -> main` 的 PR 经 Codex 审查与 CI 通过再合并。
- `dev -> main` 合并建议使用普通 Merge Commit（若使用 Squash Merge，合并后需及时将 `dev` 对齐到最新 `main`，避免后续重复冲突）；不要开启合并后自动删除源分支，避免误删 `dev`。
- 发布新版本时，在合并进 `main` 且 CI 通过后，再在 `main` 上打 `vX.Y.Z` 标签（与 `Cargo.toml` 版本一致）并推送，触发 `.github/workflows/release.yml`。

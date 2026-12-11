# BabelSnap

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Platform: Windows](https://img.shields.io/badge/Platform-Windows%2010%2F11%20x64-0078D6.svg)](https://github.com/moonbrigt/BabelSnap/releases)
[![Latest Release](https://img.shields.io/github/v/release/moonbrigt/BabelSnap)](https://github.com/moonbrigt/BabelSnap/releases/latest)

BabelSnap 是一款基于 **Rust + Slint** 开发的 Windows 桌面翻译与截图工具，支持截图翻译与标注、划词翻译、文本与文档翻译以及本地离线 OCR。

---

## 快速开始

从 [**GitHub Releases**](https://github.com/moonbrigt/BabelSnap/releases/latest) 下载 Windows x64 版本。

- **推荐安装版** `BabelSnap-Setup-<版本>-x64.exe`，双击安装。支持中文和英文，可选择安装目录，无需管理员权限。
- **便携版** `BabelSnap-<版本>-windows-x64.zip`，解压后双击 **`BabelSnap.exe`**。

两种版本均附带 `onnxruntime.dll` 及其 Microsoft Visual C++ x64 运行库。内置免费免密引擎开箱即用。如需高精度离线 OCR，可在 **「模型池 → OCR 服务」** 中下载 RapidOCR 模型。

从 v0.1.2 起，左下角会提示发现的新版本，也可以点击「检查更新」。选择「立即更新」后，BabelSnap 会下载与当前安装方式匹配的包、校验文件并重启。可以在「通用设置」关闭自动检查。

---

## 界面预览

### 智能窗体框选与细线截图工具栏
悬停自动识别窗口边界、单击锁定或自由拉框，支持 7 类标注、无损自动长截图、独立置顶钉图、原位译图与提取文字。

![智能窗体截图与细线工具栏](assets/screenshots/capture-smart.png)

### 逐行对照与全文编辑同步 OCR
左图识别框与右侧文本行双向联动高亮，支持原地单行复制与全文编辑实时同步。

![OCR 逐行对照与原地复制反馈](assets/screenshots/ocr-review.png)

### 模块化实验室工作台
按需开关功能模块，关闭后同步回收系统热键与底层钩子。

![模块化实验室工作台](assets/screenshots/labs.png)

---

## 核心特性

- **翻译截图**：智能悬停窗口识别、浅色放大镜取色、7 类标注、无损自动滚轮长截图、置顶钉图、图片原位译图、OCR 逐行对照/全文编辑；OCR 与本地翻译模型均点击按需加载。
- Windows 截图时点击「保存」或按 `Ctrl+S` 可另存为 PNG，取消后可继续编辑。长截图遇到局部滚动区域时，将鼠标移到该区域，按空格自动滚动，也可以手动滚动。
- 实验室可开启「静默截图 OCR」并直接复制识别文本，截图中可按 `Ctrl+T` 钉图，也可设置全局「快速钉图」快捷键。
- **窗口翻译**：双栏文字翻译、图片原位译图、Office（`docx` / `pptx` / `xlsx`）与 PDF 文档翻译及结果导出。
- **划词翻译**：默认按住 `Ctrl` 拖选文字，选完后松开鼠标和按键。也支持快捷键、悬浮按钮、双击复制、自动触发与应用黑名单。
- 窗口翻译、截图翻译和划词翻译分别保存目标语言。划词弹窗内切换语言只影响本次选区。
- Windows「通用设置 → 开机自启」使用当前用户的注册表 Run 项，隔离模式不会修改系统自启。
- **共享模型池**：统一管理 20+ 翻译引擎（大陆免密直连、云端 API、Ollama / LM Studio、本地 `llama-server` GGUF）及多档离线 RapidOCR（`PP-OCRv6` / `PP-OCRv6 medium` / `PP-OCRv5 server`）、Windows 系统原生 OCR 与云端坐标 OCR；所有凭据由 Windows DPAPI 加密存储。
  可在「模型池」设置全局默认翻译模型和 OCR 服务，各模块可以跟随默认或单独指定。升级时会保留已指定的模块模型。
- **故障排查**：在「实验室 → 开发者模式」中开启脱敏诊断日志，并复制诊断摘要用于反馈。终端排查划词时，设置 `BABELSNAP_SELECTION_LOG=1` 后启动程序，划词事件会同时写入 stderr 和 `<data-root>/logs/diagnostics.log`。
- **轻量资源策略**：`llama-server` 默认空闲 60s 自动卸载，RapidOCR 默认空闲 120s 自动卸载，并支持手动一键释放。

---

## 从源码构建（Windows）

环境要求：Windows 10/11 x64、Rust stable 工具链。

```powershell
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo build --release --locked -p bs-app
```

隔离模式运行（不写入用户正式配置目录）：

```powershell
cargo run --release -p bs-app -- --isolated --data-root .tmp/dev-data
```

---

## 仓库结构

| 路径 | 职责 |
|---|---|
| `crates/bs-core` | 纯领域模型、`ProviderRegistry` 单一事实源、分片/拼接/标注几何算法（零 UI/OS/网络依赖） |
| `crates/bs-storage` | 隔离路径解析、配置持久化与损坏恢复守卫、SQLite FTS5 历史库、系统密钥库封装 |
| `crates/bs-providers` | 翻译适配器、云端坐标 OCR、本地服务发现与 `llama-server` 生命周期管理 |
| `crates/bs-ocr` | 本地 RapidOCR 生命周期（按需加载与空闲卸载）及系统原生 OCR 路由 |
| `crates/bs-docs` | 图片原位译图渲染、Office OpenXML 提取回填与 PDF 桥接 |
| `crates/bs-capture` | 截图会话状态机、长图拼接编排、标注命令栈与工具栏渲染 |
| `crates/bs-platform` | 平台能力 Trait 与 Windows 主实现 |
| `crates/bs-app` | Windows 桌面主入口与 `ui/*.slint` 声明式原生界面 |

---

## 问题反馈与版本说明

- 项目目前处于持续迭代阶段，欢迎通过 [**GitHub Issues**](https://github.com/moonbrigt/BabelSnap/issues/new/choose) 反馈 Bug 或提出功能建议。
- 反馈划词、截图或识别相关问题时，可在 **「实验室 → 开发者模式」** 复现后点击 **「复制诊断摘要」** 一并附上（摘要仅含阶段与耗时，不含原文、译文、剪贴板或密钥）。
- 各版本更新记录与安装包请查看 [**GitHub Releases**](https://github.com/moonbrigt/BabelSnap/releases)。

---

## 开源协议与致谢

- 本项目采用 [**MIT License**](LICENSE) 开源。
- 界面基于 [Slint](https://slint.dev/) 构建，依据 Slint Royalty-free Desktop License 2.0 展示官方归属标识：

  <a href="https://slint.dev">
    <img src="https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png" alt="Made with Slint" width="160" />
  </a>

- Windows 发行包内附带的 `onnxruntime.dll` 来自 [Microsoft ONNX Runtime](https://github.com/microsoft/onnxruntime)（MIT License）。

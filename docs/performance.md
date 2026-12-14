# 性能测量

以同机同配置的 Release 版本作对比。记录系统、显示器分辨率及缩放、渲染器、进程版本、模型版本、输入规模、后台负荷和是否已加载模型。每次用新的隔离路径，避免读取正式设置或复用前一进程的样本。

## 复现

以下 PowerShell 示例使用仓库根目录和当前 Rust 工具链。

```powershell
$run = Join-Path '.tmp/performance' ([guid]::NewGuid().ToString())
$env:BABELSNAP_DIAG_LOG = '1'
cargo run --release --locked -p bs-app -- --isolated --data-root $run
Get-Content (Join-Path $run 'logs/diagnostics.log') | Select-String '^timing |^capture '
Remove-Item Env:BABELSNAP_DIAG_LOG
```

只给被测进程开诊断。日志在隔离目录的 `logs/diagnostics.log`，由有界队列异步写入。诊断关闭时 `Trace` 不创建任务编号。进程重启会重置编号，日志滚动、队列拥塞或异常退出可能丢事件。分批收集并核对预期总次数，缺失的记录单列。

冷启动和托盘驻留可在启动命令末尾分别加 `--smoke-exit-ms 2000`、`--smoke-tray-exit-ms 2000`。计时从应用内部开始，`startup_ms` 到首次显示调用返回，`ready_ms` 到收到工作台状态。热唤出另测常驻进程的显示和可输入。启动第二进程发信号时，单独报告进程创建开销。RSS 分别记录前台和托盘驻留，另列截图期间峰值及关闭后回落。

## 计时边界

每个 `timing` 行带进程内 `id` 和枚举 `stage`。`elapsed_us` 从同一操作的开始时刻累计，两个里程碑相减可得中间用时。`interval_us` 是单段耗时，可能与其它阶段重叠。跨线程复制 `Trace`，异步服务用 `bs_providers::with_trace` 传给下游。禁止传入原文、译文、屏幕或剪贴板内容、凭据、端点和文件路径。

| 入口 | 起点与主要阶段 | 解释 |
| --- | --- | --- |
| 窗口 | 收到唤醒请求 → `WindowShow` → `WindowReady` | 到达 UI 线程、显示且工作台就绪。实际输入用系统事件复核。 |
| 窗口翻译 | `WindowRequest` → `WindowResponse` → `WindowDelivered` | 最后一个阶段表示有效结果已交给界面。 |
| 划词 | 松鼠标或快捷键采样 → `SelectionQueue` → `SelectionAcquired` → `SelectionFeedback` | 串行队列启动、已取得文本、浮窗显示调用成功。需要等待松键时另记 `SelectionKeysHeld`，直接取到文本时无此等待。 |
| 划词翻译 | `SelectionRequest` → `SelectionResponse` → `SelectionDelivered` | 从同一采样点计算到译文可用，用户持键时长单列。重试从点击时重新计时。 |
| Windows 截图 | 热键回调或应用内触发 → `CaptureDispatch` → `DesktopGrab` → `WindowCandidates` → `OverlayFirstPaint` | 分开调度、冻结桌面、候选枚举、建窗与首次绘制。首次绘制在 GDI 提交后记录。 |
| 原位翻译 | `ImageQueue` → `ImageTranslated` → `ImageDelivered` | 提交后的调度、译图生成、有效结果交给对应覆盖层或钉图。 |
| OCR | `OcrQueue` → `OcrRecognized` → `OcrEditable` | 进入识别工作、结构化结果返回、编辑窗显示。选择提取文字时独立计时，不含框选时间。 |
| 本地 OCR | `OcrModelQueue`、`OcrModelLoad`、`OcrInfer`、`OcrLayout`、`OcrReused` | 分别记录槽位及阻塞调度、实际加载、识别、阅读顺序、同图复用。系统 OCR 内部加载包含在识别中。 |
| 校对后翻译 | `OcrTranslateRequest` → `OcrTranslateResponse` → `OcrTranslateDelivered` | 当前编辑内容提交、返回、有效结果交付。 |
| 服务与模型 | `NetworkRequest` → `NetworkResponse` → `NetworkBody`，`ModelLoad` | 发请求、响应头或传输失败、正文读完或读取失败。提前失败可无正文事件。同一操作可能有多次请求，禁止跨请求直接相减。`ModelLoad` 仅本机模型服务实际启动时出现。 |
| 历史 | `HistoryWrite` | 后台线程执行持久化的区间，包含写入失败。关闭记录时可缺省。 |

显示回调、渲染完成、系统合成以及屏幕实际呈现是不同的测量点。需要验证交互时，记录消息投递、窗口可见、可响应和 `DwmFlush` 返回。测得的上界仍含探针调度。不能以 UI 属性赋值时间代替物理显示时间。

## 回归测试

```powershell
cargo test --locked -p bs-app --bin bs-app local_service_completes_b_before_a
cargo test --locked -p bs-app --bin bs-app delivers_translation_even_when_history_cannot_open
cargo test --release --locked -p bs-app --bin bs-app capture_frame_benchmark -- --ignored --nocapture --test-threads=1
cargo test --release --locked -p bs-app --bin bs-app ctrl_drag_to_native_popup -- --ignored --nocapture --test-threads=1
```

后两项针对 Windows。截图基准在 1080p 和 4K 合成画面上测悬停与拖动，分别跑完整重绘和局部更新，每组预热 24 帧、记录 120 帧。真实会话结束时 `overlay_frames` 输出 1 ms 桶的分位估计，超过 2 s 的桶仅报下界。另跑逐像素测试确保局部更新与完整重绘相同。

划词测试需要空闲交互桌面。它先在隔离环境搜索、开关和设置划词，重开配置并核对模块独立性。随后只向自己的 Win32 编辑框发鼠标消息，在监听回调的边界模拟 Ctrl，使用 UI Automation 读取测试文本，通过本机回环服务返回固定译文并验证浮窗、焦点和复制回调。复制目标为内存，禁用系统剪贴板回退。测试不证明硬件钩子、第三方应用或真实翻译质量。真实应用取词、不同 DPI 和多屏另验。

Windows 本地 OCR 测试还需要系统英文 OCR、兼容的本机 ONNX Runtime 和 RapidOCR 模型目录。使用独立 PowerShell 会话，将下面的示例路径指向现有资产。

```powershell
$env:BABELSNAP_FEEDBACK_REVIEW = $null
$env:BABELSNAP_REVIEW_060 = Join-Path (Get-Location) ".tmp/performance/$([guid]::NewGuid())"
$env:BABELSNAP_DIAG_LOG = '1'
$env:ORT_DYLIB_PATH = (Resolve-Path '.tmp/local-runtimes/onnxruntime/onnxruntime.dll').Path
$env:BS_REVIEW_058_BASE = (Resolve-Path '.tmp/dev-data/real-ocr/models/rapidocr').Path
cargo test --release --locked -p bs-app --bin bs-app installed_ocr_cold_hot_and_editor_delivery -- --ignored --nocapture --test-threads=1
cargo test --release --locked -p bs-app --bin bs-app installed_rapid_window_interactions -- --nocapture --test-threads=1
```

第一项从提交合成图片开始，分别测首次识别和同一钉图对象连续 30 次提取、编辑窗可用、内存复制。换空图、引擎或卸载后必须重新识别。等待默认 120 秒空闲卸载并再次调用。第二项检查编辑、键盘定位、逐行对应、翻译取消和故障恢复。两项必须串行执行，复制到测试接收器。识别结果一致性与字词准确率分别评估。

按场景保留全部样本。冷启动、首次加载逐次列出，热路径建议至少 30 次。将成功样本升序排列，第 `ceil(p × n)` 个值作为 P50、P95，另列最慢值。失败数、取消数、超时数和缺失数以所有发起操作为分母逐项报告。区分本机回环、真实在线和本地模型。发生时延回退时先比较各段耗时，再核对 CPU、内存、句柄、后台负荷及错误率。

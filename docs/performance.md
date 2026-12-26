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

## Windows 截图会话

在空闲、已解锁的交互桌面上用同一份 Release 测试程序对比。基准只在内存中抓取当前桌面，每种启动方式预热 2 次、记录 20 次。环境变量只影响这项测试。

```powershell
$env:BABELSNAP_BENCH_SEPARATE_DIB = '1'
cargo test --release --locked -p bs-app --bin bs-app capture_session_benchmark -- --ignored --nocapture --test-threads=1
Remove-Item Env:BABELSNAP_BENCH_SEPARATE_DIB
cargo test --release --locked -p bs-app --bin bs-app capture_session_benchmark -- --ignored --nocapture --test-threads=1
```

启用变量时用普通区域抓屏和独立的显示 DIB，清除变量后跑生产路径。生产路径在抓屏时并行准备放大镜和主工具栏的背景。两份缓存均按物理尺寸和缩放比例更新，每份上限 2 MiB。超限直接绘制，退出截图时释放。图标、状态和放大镜内容按当前画面绘制。大图分两段转为不透明 RGBA，保留独立原图。抓屏 DIB 同时承担绘制和显示，GDI 刷新后 tiny-skia 借用其中的像素。首帧就地遮罩，更新时从原图恢复变化区域，提交前将每个受影响的像素转回 BGRA 一次。标注采样保留完整的原始范围，避免切分改变马赛克网格。两种模式还有准备和像素转换的差异。要比较改动前后，分别构建两版并清除上述变量，按 A→B、B→A 运行。

会话基准每次都创建新截图线程，测量冷线程的开销。实际主窗口可复用刚结束任务的空闲线程。另测按钮点击到窗口响应，记录是否连续触发及上次关闭后的间隔。`first` 和 `immediate` 从启动截图线程计至首次绘制后的 `DwmFlush` 返回，`*_gdi` 截止于应用提交，`*_paint` 从处理绘制消息开始。`grab` 包括启动和并行准备，`setup` 包含建窗，`show` 单独计时。`restore` 计背景恢复，`mask` 计首帧原地遮罩，`chrome` 计装饰绘制，`surface` 计提交前的像素转换，`present` 计完整提交。子阶段含两种启动样本，分位数不能相加。

立即拖放通过启动队列回放按下、移动、松开，并在第一次 `DwmFlush` 后检查桌面上的八个手柄。后续拖动从向测试窗口投递消息开始，逐帧核对选区和拖动状态。手柄检查点放在同一个物理显示器内，测量时应避免窗口遮挡。基准窗口不抢焦点，无法证明真实热键、物理输入、窗口显示至首次绘制之间的每次合成和屏幕扫描时序。

另用新隔离目录运行 `bs-app.exe --isolated --data-root <目录> --smoke-tray-exit-ms 18000`。自动化探针只向该进程投递热键消息和覆盖层的按下、移动、松开、Esc。记录启动后 2 秒、每次窗口销毁后 60 毫秒和第 20 次结束后再等 4 秒的 `WorkingSet64`、`PrivateMemorySize64`（分别除以 1 MiB）及 `GetGuiResources` 的 GDI、USER 计数。首次注册窗口类和光标会改变基数，从首次关闭后逐轮比较。用 `repeated_overlay_cleanup` 单独检查位图、DC 和动作源引用的释放。

覆盖层退出时释放原图、DIB、放大镜底图和会话内的字形缓存。空闲线程最多再等待约 2 秒接收下一次截图，等待中可能持有 Windows 辅助对象。分别记录刚关闭和线程退出后的句柄数。连续截图会重置 2.5 秒的空闲计时器，回到托盘且没有活动截图、静默识别或可见应用窗口时才整理工作集。区分即时释放与延迟回收，单看工作集无法判断堆分配是否泄漏。

**历史对照（第二阶段）**　2026-12-14 在 Windows x64 GNU Release、单屏 1920×1080 上正反序各测一组。连续 20 次拖选取消后，原版空闲工作集为 17.582、18.371 MiB，复用 DIB 并延迟回收后为 1.828、1.785 MiB，后者的 Private Bytes 为 10.625、10.613 MiB。测试窗口首帧 P95 分别从 53.099、48.143 ms 降到 48.374、48.003 ms。立即拖放 P95 分别从 56.882、46.683 ms 变为 50.540、57.021 ms，未观察到稳定改善。

### 历史对照 · 004 首帧和早期输入实测

2026-12-14，Windows x64 GNU Release，i5-11260H、Intel UHD、单屏 1920×1080、125%、165 Hz。A 为 `8a37b53` 加同口径探针，B 为本次优化。按 A、B、B、A 各运行一次，每次每个场景预热 2 次再测 20 次。下表为 P50/P95，单位 ms。启动子阶段每列汇总普通与立即拖放共 40 次。交互行计至 `DwmFlush`。

| 阶段 | 正序 A | 正序 B | 反序 B | 反序 A |
|---|---:|---:|---:|---:|
| 启动与抓屏 | 25.160/29.451 | 25.069/29.337 | 25.603/29.833 | 25.749/30.194 |
| 候选窗口 | 0.397/0.879 | 0.389/0.645 | 0.393/0.798 | 0.400/0.641 |
| 创建窗口 | 1.115/1.755 | 1.065/1.707 | 1.129/2.094 | 1.163/2.576 |
| 窗口准备（含创建） | 1.191/1.903 | 1.081/1.712 | 1.151/2.095 | 1.238/2.638 |
| 显示窗口 | 1.282/1.694 | 1.232/1.732 | 1.280/1.695 | 1.218/1.820 |
| 恢复背景 | 2.370/3.235 | 1.076/1.961 | 1.238/1.954 | 2.332/2.992 |
| 原地遮罩 | — | 1.628/2.277 | 1.456/2.221 | — |
| 绘制装饰 | 6.804/8.045 | 3.603/7.898 | 3.808/8.838 | 6.512/7.682 |
| 回写 DIB | 1.857/2.656 | 0.166/0.612 | 0.180/0.469 | 1.715/2.856 |
| 整帧提交耗时 | 1.573/2.161 | 1.908/2.765 | 1.799/2.487 | 1.474/1.922 |
| 普通首绘 | 13.077/15.307 | 7.497/8.634 | 7.291/8.729 | 12.805/14.787 |
| 首帧 GDI | 42.517/47.045 | 36.341/39.432 | 35.717/39.858 | 43.054/47.643 |
| 首帧 DWM | 46.523/52.609 | 40.538/41.383 | 40.648/47.237 | 46.908/53.045 |
| 立即拖放首绘 | 13.052/14.406 | 9.845/11.204 | 10.284/12.303 | 12.145/13.742 |
| 立即拖放 GDI | 41.869/47.927 | 37.064/45.137 | 39.624/45.589 | 41.860/47.307 |
| 立即拖放 DWM | 45.619/51.493 | 39.284/50.435 | 44.292/50.850 | 45.674/50.731 |
| 首次按下拖动 | 11.842/17.941 | 12.518/19.100 | 12.344/18.722 | 12.262/18.309 |
| 快速到边 | 11.758/12.213 | 12.008/12.547 | 11.656/12.266 | 11.695/12.172 |
| 反向拖放 | 12.265/18.381 | 12.216/17.997 | 12.111/17.748 | 12.319/18.129 |
| 连续拖动 | 11.964/12.575 | 11.008/12.543 | 11.636/12.629 | 11.933/12.518 |
| 右键重选 | 11.962/12.210 | 12.132/12.273 | 12.050/12.400 | 11.915/12.261 |

独立 1080p 探针每组 20 次。保留 `SRCCOPY | CAPTUREBLT`，正反序的 `BitBlt` 分别为 20.359/22.884、20.846/21.819 ms。去掉 `CAPTUREBLT` 为 19.995/23.171、19.927/21.533 ms，尾延迟收益不稳定且会影响分层窗口。全屏转 RGBA 从 2.639/3.041、2.616/3.464 降至 1.890/2.620、1.940/2.400 ms。保留独立且不透明的 RGBA 原图，供取色、标注和导出共用。

单独的 DXGI Desktop Duplication 探针中，创建设备和复制会话耗时 25.068/28.553 ms，冷启动到可读图像为 38.364/44.228 ms。热读为 2.546/3.192 ms，但交替黑白标记有 4/20 次读到旧值，静止桌面在 8 ms 限时下有 12/20 次超时。探针持有会话和读回缓冲时工作集/专用字节从 7.86/1.39 升至 51.05/55.80 MiB，整理工作集后仍为 0.62/55.53 MiB。未引入常驻图形设备。

两轮首帧 GDI P95 均降低约 16%，仍高于 25 ms 目标。立即拖放的 GDI 提交有改善，DWM P95 未稳定下降。两版各 40 次正式样本首次读回均命中八个手柄，未复现历史 3/61。确定性测试另覆盖按下、移动由早期队列回放，松开消息紧跟首次绘制消息的交接顺序。首次按下拖动、快速到边和右键重选的 P95 有小幅上浮。

独立 20 轮探针记录如下，内存单位 MiB。

| 时间点 | 工作集 | Private Bytes | GDI | USER |
|---|---:|---:|---:|---:|
| 启动 2 秒 | 2.930 | 9.707 | 26 | 29 |
| 首次关闭 | 17.637 | 10.066 | 29 | 30 |
| 第 20 次关闭 | 18.156 | 10.691 | 29 | 30 |
| 再空闲 4 秒 | 2.691 | 10.645 | 29 | 30 |

另起一个隔离进程连续运行两组，每组 20 次后空闲 4 秒。两次空闲工作集为 2.703、1.742 MiB，Private Bytes 为 10.746、10.684 MiB。预热后未观察到持续增长，首次关闭后每轮 GDI/USER 均为 29/30。

## 回归测试

```powershell
cargo test --locked -p bs-app --bin bs-app local_service_completes_b_before_a
cargo test --locked -p bs-app --bin bs-app delivers_translation_even_when_history_cannot_open
cargo test --release --locked -p bs-app --bin bs-app image_workspace_timing -- --ignored --nocapture --test-threads=1
cargo test --release --locked -p bs-app --bin bs-app capture_frame_benchmark -- --ignored --nocapture --test-threads=1
cargo test --release --locked -p bs-app --bin bs-app ctrl_drag_to_native_popup -- --ignored --nocapture --test-threads=1
```

图片测试每进程生成一张 1920×1080 的浅灰 PNG。按任务号顺序读入文件，解码后使用本机回环响应返回两行带坐标的 OCR 结果，并发翻译，按相反顺序返回两段译文。计至接收控制器的图片结果，包含译图渲染和导出准备。断言原图完整、译图有变化、译文顺序正确且导出内容非空。舍弃前两次预热，记录后 20 次 `image_workspace` 行。界面绘制、用户点保存之后的磁盘写入和真实服务等待时间另测。

后两项针对 Windows。截图基准在 1080p 和 4K 合成画面上测悬停与拖动，分别跑完整重绘和局部更新，每组预热 24 帧、记录 120 帧。真实会话结束时 `overlay_frames` 输出 1 ms 桶的分位估计，超过 2 s 的桶仅报下界。另跑逐像素测试确保局部更新与完整重绘相同。小尺寸样例还对照完整双线描边，核对选区角部和直边在不同 DPI 下的颜色。Release 的 4K 标注拖动及选区移动测试使用原有 16.7 ms 上限。若并发运行时超时，保留失败记录，隔离执行同一组用例并单列负载差异。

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

第一项从提交合成图片开始，分别测首次识别和同一钉图对象连续 30 次提取、编辑窗可用、内存复制。换空图、引擎或卸载后必须重新识别。等待默认 120 秒空闲卸载并再次调用。第二项检查编辑、键盘定位、相邻行框对应、翻译取消和故障恢复。两项必须串行执行。识别结果一致性与字词准确率分别评估。

以上命令只复制到内存接收器。`BABELSNAP_REVIEW_060` 会输出逐行对照和复制反馈截图。请保持 `BABELSNAP_FEEDBACK_REVIEW` 未设置。只有确认允许覆盖系统剪贴板后，才将该变量设为截图目录。它会让第二项点击“复制全文”时向 Windows 剪贴板写入一次合成文本并读回校验。

按场景保留全部样本。冷启动、首次加载逐次列出，热路径建议至少 30 次。将成功样本升序排列，第 `ceil(p × n)` 个值作为 P50、P95，另列最慢值。失败数、取消数、超时数和缺失数以所有发起操作为分母逐项报告。区分本机回环、真实在线和本地模型。发生时延回退时先比较各段耗时，再核对 CPU、内存、句柄、后台负荷及错误率。

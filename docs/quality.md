# BabelSnap 翻译质量复测

质量分层记录。取词核对选区和实际请求，OCR 核对文字与位置，语言核对源、目标和检测码，分片用回声核对逐字一致，译文质量由熟悉语对的人盲评，最后核对回填文件和历史。任一层的成功都不能换算为下一层的准确率。

## 输入与隔离

`quality/text.tsv`、`quality/languages.tsv` 和 `quality/images.tsv` 是项目自编样本，不含用户内容。参考译文是可接受译法的候选，需要相应语对审校。相同来源的语对、变体和重复文本只属于一个分组。先用 `dev` 定位问题，修改方案固定后再评 `test`，不根据留出集反复改规则。

在 Windows 项目根目录，用已有 Python 运行。生成图片复用 PDF 工具使用的 Pillow，字体来自本机。图片是确定性排版合成图，不能替代实际应用截图、多屏和系统 DPI 检查。每张图记录字体、文本、边框与 PNG 的 SHA-256。比较两版时共用同一份已生成目录。

```powershell
python -B -m unittest discover -s quality -v
python -B quality/fixtures.py .tmp/quality/fixtures
```

文本共 390 个方向样本，最初留出 78 个。历史复测已经用到其中 40 个基础编号，涉及全部 13 个留出组。保留原有分组和编号用于复现。评估新策略的泛化表现时须另取未参与调试的材料。

中英日韩 12 个方向各 20 条，中英双向各追加 40 条，另有简繁、法德西俄等方向抽检。`text.jsonl` 为手动源语言，`auto.jsonl` 在同一批样本上请求自动判断，不能把二者视作独立语料。图片共 60 张，12 个场景各 5 张，其中每组留出 1 张。原文中竖线标记可见的行或单元格，双栏按左栏从上到下再读右栏，表格按行。

## 本地 OCR

使用已在本机安装的原生语言包和 RapidOCR 包。模型目录与应用配置分离。下列路径是隔离目录示例，请指定已有的文件。只识别固定编号的图像。指定独立的新报告文件，避免覆盖既有读数。

```powershell
$env:BS_TEST_RAPIDOCR_MODELS_DIR=(Resolve-Path .tmp/dev-data/real-ocr/models).Path
$env:ORT_DYLIB_PATH=(Resolve-Path .tmp/local-runtimes/onnxruntime/onnxruntime.dll).Path
$env:BS_OCR_FIXTURES=(Resolve-Path .tmp/quality/fixtures).Path
$env:BS_OCR_REPORT=Join-Path (Get-Location) .tmp/quality/run.csv
cargo test --locked -p bs-ocr --test quality -- --ignored --nocapture
python -B quality/ocr.py .tmp/quality/fixtures .tmp/quality/run.csv .tmp/quality/scored
```

- 采集程序在计时开始前对实际送入识别的 PNG 和本次的 `images.jsonl` 计算 SHA-256。原始 CSV 的每一行都带有两项哈希，包括失败和重复调用。评分时逐行核对采集记录、当前图片和标注。比较时再次核对两版各引擎的逐图哈希。缺少采集哈希的旧 CSV 和评分 JSON 仅作历史观测保留，不能用现有文件补签。需要正式对比时重新采集两版。
- 两版先分别评分并保存至不同目录，再执行 `python -B quality/compare_ocr.py .tmp/quality/scored-before .tmp/quality/scored-after`。仅比较相同引擎与图集，另存权重与运行库哈希、原生语言包、系统版本、构建参数和并行负载。可用 `$env:BS_OCR_ENGINES='windows-native-ocr,rapidocr-default'` 指定本地引擎子集。
- 显式指定原生 OCR、PP-OCRv6 small、medium 和 PP-OCRv5 server，语言为自动。禁止回退后计入所选引擎。失败单列，全部失败的引擎没有字错率。空结果按整图漏字计入。
- 字错率按同一张图的可见文字顺序拼接，保留大小写、空格与标点，按 Unicode 标量统计编辑距离。汇总为总编辑距离除以总原文字数。换行符不计入该值，另报错序图数、漏行、额外行和错框。
- 参考框与识别框按文字相似度和交并比贪心一对一配对。交并比至少 0.25 或文字相似度至少 0.75 才参与。未配对的参考行与预测行分别计漏行与额外行。已配对且交并比不足 0.5 计错框，出现任意逆序对计一张错序图。该启发式指标无法准确区分所有合并、拆行和移动场景，需复核逐图记录。
- `image` 记录每图首次识别总时间，`reload` 明确卸载 RapidOCR 会话后复测 5 次，不等于清空系统文件缓存。原生系统内部加载不可分离。`warm` 反复传入同一 PNG，`pinned` 对同一存活截图执行 30 次并核对文字和框不变。用同机同配置的 P50、P95、最大值和失败次数对照，模型加载和识别阶段见开发者计时。
- 仅同一个仍存活的本地截图对象可复用最近一次识别，最多 30 秒。语言、模型、会话或像素对象改变即重新识别。文件、静默识别、远端引擎和回退结果不复用。不留存图像副本，缓存只驻留内存。应用诊断与此处的自建样本评测分开，业务诊断禁止记录文字或图像。

### 独立版面与低对比度样本

用 `python -B quality/layout_fixtures.py .tmp/quality/layout` 生成独立 L 组。再次运行上面的 OCR 命令，把 `BS_OCR_FIXTURES` 改为新图集，`BS_OCR_REPORT` 改为新文件。L 组单独计每图首次耗时，重复调用与重载仍使用原 I 组。两组各自对照，不合并为单一准确率。

L01–L16 覆盖九种语言、浅深色自编帖子、技术条件、代码、网址、菜单、聊天、带跨栏标题的双栏、无边框表格和按钮。帖子使用自编句子与合成头像，不能当作用户原图。标注中的 `protected` 是需逐像素比对的区域，坐标按左上包含、右下不含计。已用于诊断的样本转作回归，另备独立样本复测。

用 `python -B quality/layout_fixtures.py .tmp/quality/multilingual --multilingual` 另建扩展图集。前 28 张保留原标注，L29–55 覆盖九种源语言，每种各有跨行正文、菜单和单条提示。L56–64 核对九个目标语，八张使用同一英文图片，译入英文时使用含义相同的简中图片。重复图仅用于语言对照，单列统计，避免放大英文在 OCR 字错率中的权重。识别使用自动语言，实译使用标注语言。统计时单列未返回文字的样本，不把空结果当作翻译成功。

扩展样本的 `language`、`target` 和 `split` 随每个请求传递。原文按人工标注的段落拼接，中日文换行直接相连，韩文和西文补空格，菜单各行独立。OCR 全文、逐行、分段分别用实际识别结果。按下方“回填复核”流程重建图像，逐项核对 `check` 及其相邻反例，记录全文提示或原图保留的数量。源语言、目标语言、识别结果或模型改变后，在新目录生成对应请求和结果。自动字错率、区域保护、真值语义各自计数。

L17–L28 按相同文字区域分别评估原图、对比度拉伸和两倍插值放大。按字号、深浅底、抗锯齿和缩放分组。`preprocessing.jsonl` 只记录生成变体的处理时间。调度和推理计时看 OCR 报告。Windows 原生识别只对低反差、背景单一的小块不透明灰阶文字尝试原尺寸拉伸。单次测量不能证明时延稳定改善。

## 分片与语种

```powershell
cargo test --locked -p bs-providers --test providers
cargo test --locked -p bs-ocr --test ocr
cargo test --locked -p bs-docs --lib
```

协议用例仅使用本地回环。检查目标代码、手动源语言与自动检测、各预算的上限、中文标点、空格、换行、URL、占位符、单位、代码和强制分片。所有适配器的语言转换以 `ProviderRegistry` 为准。DeepLX 的简繁目标码同为 `ZH`，Yandex 免费版同为 `zh`。仍需用 L01、L03、L05 等样本观察真实输出字形，不能由请求码直接推断输出。新增语言要覆盖应用显示名、源及目标索引、协议、回显、历史与导出。

## 语义、断行及术语

在本机内置 HY-MT 的试验路径中，简中译英使用保留原意和格式的提示。含“次”时另提醒核对条件、否定和次数。自动源语言只在汉字占多数且未见日文假名或韩文音节时尝试同一提示，检测码仍以服务响应为准。源文出现与指令重复的“保留”“原文”“格式”等词时缩短指令，降低指令混入正文的风险。自动源输入以汉字为主且明确表示几次时，译入日文或韩文也用中文模板。用退款与提款、一次授权与单份证件、混合代码等相邻例交叉检查。语义错误应列出原句和译文，自动源语言返回 `auto` 时记为未知。

窗口和划词结果比较常见 printf 参数、编号参数和命名占位符。未编号参数还核对次序。发现变化时提醒核对，不自动改写译文。相同类型的参数互换、格式串语义和其余模板语法仍要人工检查。

英译简中和自动源译简中的超长文本，在按句切分留下不足预算八分之一的短尾段时，允许把上片末尾的完整句子移入尾片。逐字重组和片数必须保持，检查断点前后的指代、金额和次数。对于图片中独立的短英文标签，用软件界面语境，正文、代码和普通文本框不复用该提示。带账号的同框消息只翻译正文，保留原账号，图形边界不清时另看完整译文。

`scored/context.jsonl` 将 I01 否定、I02 英文断词、I03 指代、I05 条件和 I06 独立菜单拆成原始文本、OCR 全文和原位逐行三条路径。每图人工原文只出现一次。只对非空输入进行实译，复核空结果和漏行。逐行结果按该引擎 JSON 的 `context[].lines[].box` 回到原图，禁止根据字符串相似度把合并的译句强行塞回多个行框。`linebreaks.jsonl` 把 I01 至 I10 的原文分别用一个和两个换行符连接，同一模型逐项核对独立菜单是否漏译，检查连续正文的条件、指代和断词。不能用单一样本推断所有段落都应合并或拆开。

仅将自建或获明确授权的样本交给已授权引擎。模型、版本、采样、费用、隐私范围和时间必须有实际运行记录。评测脚本不会自行连接翻译服务。每次运行生成 JSONL，每条包含输入的 `id`、`source`、`target`、`text`，补充 `engine`、`version`、`privacy`、`cost`、`ms`，以及 `output` 或 `error`。自动检测结果可填 `detected`。不得将用户凭据、错误响应体或私人文本写入评测文件。

```powershell
python -B quality/blind.py prepare .tmp/first.jsonl .tmp/second.jsonl .tmp/review --split test
python -B quality/blind.py summarize .tmp/review
```

只给审校人 `review.jsonl`。两版按同一输入配对，左右顺序随机。按忠实度、完整度、术语一致性、自然度分别填写 `fidelity`、`completeness`、`terminology`、`fluency`，值为 `A`、`B` 或 `tie`。填写 `reason`，对 B09 和 B11 一起复核缓存命中率的译法。关键错误记录在 `critical_A` 或 `critical_B` 数组，类型为 `negation`、`condition`、`number`、`unit`、`missing_step`、`reversed` 或 `language`。`key.jsonl` 由评测人单独保留。汇总按语对列出实际分母、失败、判优、关键错误和成功调用的中位耗时，0、1 分别代表第一次和第二次运行。

语言检测只统计请求源为 `auto` 且显式返回检测码的成功调用。手动指定的源语种和回传的 `auto` 均不能证明已检测到语言。分别报告自动请求成功数、返回检测码数和与标准源语种完全一致的数量。协议别名和简繁合并码单独复核。

## 本机专用模型的对照实验

评测程序只加载模型目录内校验通过的 HY-MT 权重。用进程环境变量 `BABELSNAP_HYMT` 和 `BABELSNAP_LLAMA_SERVER` 分别指定 GGUF 和本机运行程序，`BABELSNAP_CORPUS` 指向自编 JSONL，`BABELSNAP_EVALUATION` 指向尚不存在的输出文件。运行 `cargo test --locked -p bs-providers --test providers local_translation_corpus -- --ignored`。输出含原文和译文，必须使用隔离目录和已授权的内容。

将 `BABELSNAP_HYMT_TRIAL=1` 仅传给单次测试进程，可在内置 HY-MT 上使用完整目标语言名、单轮指令和贪心解码。关闭进程即退出试验。该试验不更换引擎，不影响其他模型。按 [HY-MT 模型卡](https://huggingface.co/tencent/HY-MT1.5-1.8B) 区分中文及其他语种的输入模板。对照时对同一批原文生成两个不同的输出文件，保留失败行。分别执行 `python -B quality/script_review.py 输出文件 --split test` 和上述盲评。

文字系统筛查只能定位缺失文字、候选简繁错用、明显混写和原样返回。专名和引文会产生误报，拉丁文字之间的语言错用、条件和否定反转可能漏过。更改模板和解码策略须复核独立样本的方向、条件、术语、数量和菜单完整性。自动初筛不能替代母语审校。

### 复测已知误译

`contrasts.jsonl` 把已审阅的错误样本与含义接近的反例放在一起。每对保持语向相同，第二项 ID 以 `.contrast` 结尾。按上面的离线流程运行。使用 `python -B quality/blind.py prepare .tmp/first.jsonl .tmp/second.jsonl .tmp/regression-review --split regression` 核对完整性、原文、语向及两次运行的引擎和版本，同一批内不得混用策略。再对每批执行 `python -B quality/script_review.py 输出文件 --split regression`，检查文字系统和完全相同的输出。逐对查看 `check` 指明的区别是否在两条译文中都得到保留。例如退款与提款、撤销与重做、允许一次与一张许可证。两条结果相同需要复查，结果不同也可能都错。该集的 `split` 为 `regression`，不能再把见过的样本用于证明新策略能泛化。调参后另取未见过的样本评估。

原始语料已有的例句从 `quality/contrasts.tsv` 引用。独立成对的语义反例放在 `quality/semantic_pairs.tsv`，不扩充开发或留出集。每行的 `case` 由组号、源语和目标语组成。两条原文分别对应 `reference` 和 `contrast_reference`。新增回归例后用同一份新生成的 `contrasts.jsonl` 重跑对照双方，缺少新题的历史输出仍可单独查看。不要把旧输出与补跑的单题拼成一批。

含韩文字母的译文中若出现原文里连续的两个汉字（基本区或扩展 A），且目标语为韩语，筛查程序标记 `mixed_script`。逐项检查原文、专名与引文，区分漏译和合理的汉字用法。核对否定时分开检查条件和指令，例如文件夹为空与非空两句的动作都是不要加入备份。核对数量时分别看频率和单次用量。相同指令也可能因运行顺序得到不同译文，比较前后版本时应保留输入顺序并另做逆序复测。

## 回填复核

对 `context.jsonl` 的每个逐行样本保留输入字段，追加 `output`。以相同输入、同一模型的输出和对应 OCR 报告重建原位译图。缺少译文、目标不一致或 OCR 原文变化会阻止回填。目标目录须尚未存在。

```powershell
python -B quality/ocr.py .tmp/quality/fixtures .tmp/quality/run.csv .tmp/quality/scored --translations .tmp/quality/translated.jsonl
cargo run --locked -p bs-docs --example quality_refill -- .tmp/quality/fixtures .tmp/quality/scored/rapidocr-default.jsonl .tmp/quality/rendered
```

图片验证原图与译图尺寸一致、行框对齐、深浅底对比、换行、长译文及邻近区域。Office 用实际解析器重新打开，核对有效链接文字及目标、公式、数值、样式与非翻译内容。回声必须保留原始文本节点、制表和硬换行。PDF 实测需设置 `BABELSNAP_PDF_RUNTIME` 指向可用的隔离包并复跑文档测试，否则原生测试会按可用性提前返回。

Word 和 PowerPoint 的正文与链接混排时，只保留能在原文和译文中唯一定位、边界完整且能原位回填的链接标签。不能把 `Go` 绑定到 `Google` 的开头，也不能把 `example.org` 绑定到 `new.example.org` 的末尾。标签翻译、重复或移动后如无法可靠定位，译文放入普通文本节点，原链接关系保留，点击范围需人工复核。整段只有一个链接时保留原范围。多个链接相邻且无正文可用时增加普通文本节点。重开文件时同时检查段首链接和实际关系目标。

### 图片分段与全文对照

历史逐行方案曾在极窄框内显示不完整的文字。`quality_refill` 保留逐行输入作对照。当前图片翻译保留 OCR 行与原框，并按行距、缩进和文字线索组织请求。菜单和表格采用独立区域。带垂直分隔且无横向表格线的双栏按栏读，无法确认时保持横向行序。同样像素也可能表示不同读法，含糊样本需检查原文。

使用应用同一套分段和排版代码生成实译请求并重建结果。命令中的示例路径按实际 Cargo 输出目录调整。首个命令组使用已完成且带哈希的报告。对历史 CSV 加 `--replay` 可用原图和旧行框重放新排序，不能据此推算新引擎的耗时或识别精度。当前版本的实测 CSV 直接使用引擎已返回的顺序。

行框回放无法复现图片服务依据原始词框和像素判定的全部图标。对有独立圆点的 L32 和 L35，另用同图实测文件与截图帧的识别原文、全文和输出像素。检查关闭通知预览的动作、不要开启同步的否定方向和图标保护区。分开记录实际圆点、字母 O、数字 0 和未识别到正文的情况。

```powershell
cargo build --locked -p bs-docs --example quality_layout
$layout = 'target/debug/examples/quality_layout.exe'
python -B quality/layout.py $layout .tmp/quality/fixtures .tmp/quality/run.csv .tmp/quality/plans
```

把 `plans/requests.jsonl` 作为上文专用模型评测的语料，保留每条请求及输出。包括人工原文、OCR 全文、逐行和实际分段。固定输入中的手工断词修复仅用作对照。再次核对原文、语向、版面分组、输入哈希与模型版本后重建，检查生成的 `results.jsonl` 和 `images/layout.jsonl`。如只需相同输入共用一次译文，可用 `paired.jsonl` 配合 `--paired`，此时不能声称各路径独立运行。

保持计划生成、实译和重建三个进程的 `BABELSNAP_HYMT_TRIAL` 取值一致。仅在本地托管 HY-MT 上启用试验并译向简体中文时，英文段落内原本用空格连接的两行会保留一个换行，仍作为一个请求。自动源语言仅用英文常用词和字符范围选择版面提示，保持原请求的 `auto`，不据此判定检测语言。跨行断词继续还原成完整单词，独立标签仍各发一个请求。复核 I01、I03 要同时检查第二行语义是否保留与请求条目数，模型可能输出一行完整句子。I06–08 还要核对第二项、标签顺序和对应框。

单框的非原样段落在请求中带 `image_label=true`，编号以 `.label` 结尾。模型适配器再按语言、文本和开关选择是否启用短标签提示。逐行历史对照仍走普通请求，即使输入相同也不能共用标签译文。旧计划需要在新目录重新生成，可按编号、原文、语言、模型版本和策略复用未变化的普通答复。复核 X Article 和 Save as 时，区分 OCR 本身读错、标签误译与回填误改。

```powershell
python -B quality/layout.py $layout .tmp/quality/fixtures .tmp/quality/plans .tmp/quality/refill --responses .tmp/quality/results.jsonl
```

重建后用 `coverage.jsonl` 核对所有入选图片和引擎。识别失败、空白、仅全文无行框和仅行框无全文分别记为 `ocr_failed`、`empty`、`no_boxes` 和 `no_full_text`。`rendered` 仅表示有全文及行框并生成了对照图，仍需核对 `omitted`、保护区和译文。原始 CSV 仅包含行框，不含 Windows 单词框，无法回放依赖单词位置的图标分离。此类情况另用原生识别和图片翻译实测。

对 L 组使用同一套命令并替换图集、报告与输出路径。重建带保护区的图时使用生成图集时的 Pillow 环境，`protected.jsonl` 分别记录逐行和分段回填后发生变化的 RGBA 像素数。分段回填只要改动一个保护区像素，检查即失败。两种模式均使用当前渲染器，旧版对照需另存原二进制、逐行译文与生成图片。

逐图检查标题与正文字高、行距、断行、头像、用户名、按钮轮廓和相邻段落。原位排版只清除可安全替换的原行区域，允许在未被占用的同背景留白中重排。出现不可靠的坐标、透明背景、缺字、保护区冲突或可读大小下容纳不全时保留原图区域，`omitted` 记录未绘制块数。另行查看完整译文，PDF 图像未能原位放下的译文放到原页后的续页。需实读原文和译文，图片能够重新打开仅证明格式正确。

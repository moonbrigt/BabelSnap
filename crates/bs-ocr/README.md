# RapidOCR 本地运行

首次识别时，BabelSnap 动态加载 CPU 版 ONNX Runtime，并为所选模型创建检测、文字方向分类和识别会话。切换模型时重新加载相应权重和字典。默认空闲 120 秒后释放会话和模型权重。通用设置接受 `0`，此时可在工作台手动卸载。ONNX Runtime 动态库在首次成功加载后随进程保留。

在「模型池 → OCR 服务」中打开对应档位的「文件」，可下载 PP-OCRv6 small、PP-OCRv6 medium 或 PP-OCRv5 server 模型包。下载时逐个校验文件，重试会复用已通过校验的文件，并尝试续传未完成的文件。手动导入时可粘贴基础包所在目录或其中一个文件的路径，导入会校验并复制到应用数据目录的 `models/rapidocr/`。删除模型包时，保留其他已装模型引用的文件和外部导入来源。使用 `--isolated --data-root <目录>` 时，安装位置相对于该目录。

| 基础包文件 | 用途 |
| --- | --- |
| `PP-OCRv6_det_small.onnx` | PP-OCRv6 DBNet 文字检测 |
| `ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx` | 所有内置包共用的文本行方向分类器 |
| `PP-OCRv6_rec_small.onnx` | 基础 CTC 文字识别 |
| `ppocrv6_dict.txt` | 配套 UTF-8 字典，每行一个字符或字元 |
| `onnxruntime.dll`、`libonnxruntime.so` 或 `libonnxruntime.dylib` | 对应 Windows、Linux 或 macOS CPU 架构的 ONNX Runtime ≥ 1.22，及其随包依赖 |

高精度识别首选 PP-OCRv6 medium，使用 medium 检测器和识别器，与基础包共用 v6 字典。PP-OCRv5 server 使用 server 检测器、识别器和独立的 v5 字典。各档位按原图像素坐标返回逐行四点框。

基础模型使用 [RapidAI v3.10.0 模型表](https://github.com/RapidAI/RapidOCR/blob/v3.10.0/python/rapidocr/default_models.yaml) 中的 PP-OCRv6 small 检测和识别权重及配套字典。运行库可从 [ONNX Runtime 发布页](https://github.com/microsoft/onnxruntime/releases) 获取，也可用 `ORT_DYLIB_PATH` 指定已安装运行库的绝对路径。Windows GNU、Linux 和 macOS 的 Cargo 构建无需安装运行库。

PP-OCRv5 提供韩语、泰语、阿拉伯文、西里尔文和东斯拉夫语识别包。各包独立安装，按需补齐共用的 v6 small 检测器和方向分类器，并使用各自的 mobile 识别器和 UTF-8 字典。CTC 类别按空白、字典、空格排列。阿拉伯文识别结果按从右至左的阅读顺序恢复。请按图片文字选择识别包，程序不会自动切换语种。

Windows 首次初始化模型池时，若标准包文件齐全，截图和静默截图 OCR 默认使用 RapidOCR，否则使用 Windows 原生 OCR。窗口翻译默认使用原生 OCR。之后安装、导入或恢复模型均保留已有绑定，请在对应功能中手动选择。结果窗页脚显示实际识别引擎。

Windows 上绑定 RapidOCR 的图片、截图和 PDF 图片，在所选模型包未装齐或模型无法加载时使用 Windows 系统原生 OCR。原生 OCR 使用本机已安装的识别语言。

多语种扩展可在 OCR 模型池下载或导入目录对应版本。模型池的「导入本地模型」可注册兼容的 PP-OCRv6 ONNX CTC 识别器。自定义词表可放在识别器旁，使用相同文件名和 `.txt` 扩展名。删除导入条目会解除注册并保留原文件。

验证五个语种包时，把 `BS_SCRIPT_MODELS` 设为含共用文件及五对识别器和字典的 `rapidocr/` 目录，在 Windows 上运行 `cargo test --locked -p bs-ocr real_script_packs_decode -- --ignored`。固定样本包含韩语、泰语、阿拉伯文及俄语。

启用真实推理测试时，把 `BS_TEST_RAPIDOCR_MODELS_DIR` 设为包含 `rapidocr/` 的模型目录。把 `PP-OCRv6_rec_medium.onnx` 放在该目录根部可同时验证多语种导入。执行以下命令。

```text
cargo test --locked -p bs-ocr --test ocr real_rapidocr_probe_and_reload -- --ignored --nocapture
```

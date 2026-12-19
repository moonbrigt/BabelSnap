use crate::{
    ModelAsset, ModelDownloadSource, ModelInstallState, ModelKind, ModelSource, ProviderRegistry,
};

use ModelInstallState::{NeedsConfiguration, NotInstalled, Ready};
use ModelKind::Translation;
use ModelSource::{Cloud, Free, LocalExternal, LocalManaged};

mod scripts;
mod vision;
pub use scripts::*;
pub use vision::*;

pub struct ModelPoolCatalog;

pub const HY_MT: &str = "local-hymt-1.8b";
pub const HY_MT_7B: &str = "local-hymt-7b";
pub const QWEN3_8B: &str = "local-qwen3-8b";
pub const GEMMA2_9B: &str = "local-gemma2-9b";
pub const TRANSLATEGEMMA_12B: &str = "local-translategemma-12b";
pub const RAPID_DEFAULT: &str = "rapidocr-default";
pub const RAPID_V6_MEDIUM: &str = "rapidocr-v6-medium";
pub const RAPID_V5_SERVER: &str = "rapidocr-v5-server";
pub const RAPID_MULTILANG: &str = "rapidocr-multilang";
pub const WINDOWS_NATIVE_OCR: &str = "windows-native-ocr";
pub const WINDOWS_NATIVE_OCR_NAME: &str = "Windows 系统原生 OCR";
pub const RAPID_DIRECTORY: &str = "rapidocr";
pub const RAPID_DETECTOR: &str = "PP-OCRv6_det_small.onnx";
pub const RAPID_CLASSIFIER: &str = "ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx";
pub const RAPID_RECOGNIZER: &str = "PP-OCRv6_rec_small.onnx";
pub const RAPID_DICTIONARY: &str = "ppocrv6_dict.txt";

#[derive(Clone, Copy)]
pub struct RapidOcrDownload {
    pub file_name: &'static str,
    pub size: u64,
    relative_url: &'static str,
    sha256: &'static str,
}

impl RapidOcrDownload {
    pub fn source(&self) -> ModelDownloadSource {
        ModelDownloadSource {
            file_name: self.file_name.into(),
            primary_url: format!(
                "https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/{}",
                self.relative_url
            ),
            sha256: self.sha256.into(),
            mirror_url: None,
        }
    }
}

/// RapidAI v3.10.0, with the same filenames and byte content as the v1 package.
pub const RAPID_BASE_FILES: [RapidOcrDownload; 4] = [
    RapidOcrDownload {
        file_name: RAPID_DETECTOR,
        size: 9_929_594,
        relative_url: "onnx/PP-OCRv6/det/PP-OCRv6_det_small.onnx",
        sha256: "090f04abcd9d9a7498bc4ebf677e4cb9bdce1fe4197ddb7e529f1ef44e1ff94f",
    },
    RapidOcrDownload {
        file_name: RAPID_CLASSIFIER,
        size: 1_018_508,
        relative_url: "onnx/PP-OCRv5/cls/ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx",
        sha256: "54379ae5174d026780215fc748a7f31910dee36818e63d49e17dc598ecc82df7",
    },
    RapidOcrDownload {
        file_name: RAPID_RECOGNIZER,
        size: 21_234_383,
        relative_url: "onnx/PP-OCRv6/rec/PP-OCRv6_rec_small.onnx",
        sha256: "6f327246b50388f3c176ae304bd95767ea6dc0c9ae92153ef8cbe210b3c14884",
    },
    RapidOcrDownload {
        file_name: RAPID_DICTIONARY,
        size: 74_947,
        relative_url: "paddle/PP-OCRv6/rec/PP-OCRv6_rec_small/ppocrv6_dict.txt",
        sha256: "b5f2bfe2bdd9448429e3e82b51c789775d9b42f2403d082b00662eb77e401c5d",
    },
];

pub const RAPID_V6_MEDIUM_FILES: [RapidOcrDownload; 4] = [
    RapidOcrDownload {
        file_name: "PP-OCRv6_det_medium.onnx",
        size: 62_119_454,
        relative_url: "onnx/PP-OCRv6/det/PP-OCRv6_det_medium.onnx",
        sha256: "92078b7355007ccfffcd4c8cd441a3afd4538904d06881b29a155e1e679907c2",
    },
    RAPID_BASE_FILES[1],
    RapidOcrDownload {
        file_name: "PP-OCRv6_rec_medium.onnx",
        size: 76_629_984,
        relative_url: "onnx/PP-OCRv6/rec/PP-OCRv6_rec_medium.onnx",
        sha256: "eef444829dbbe18d7fea59a3f6eb75647518d2b3a9568d27c92e42940204894b",
    },
    RAPID_BASE_FILES[3],
];

pub const RAPID_V5_SERVER_FILES: [RapidOcrDownload; 4] = [
    RapidOcrDownload {
        file_name: "ch_PP-OCRv5_det_server.onnx",
        size: 88_118_768,
        relative_url: "onnx/PP-OCRv5/det/ch_PP-OCRv5_det_server.onnx",
        sha256: "0f8846b1d4bba223a2a2f9d9b44022fbc22cc019051a602b41a7fda9667e4cad",
    },
    RAPID_BASE_FILES[1],
    RapidOcrDownload {
        file_name: "ch_PP-OCRv5_rec_server.onnx",
        size: 84_577_022,
        relative_url: "onnx/PP-OCRv5/rec/ch_PP-OCRv5_rec_server.onnx",
        sha256: "e09385400eaaaef34ceff54aeb7c4f0f1fe014c27fa8b9905d4709b65746562a",
    },
    RapidOcrDownload {
        file_name: "ppocrv5_dict.txt",
        size: 74_012,
        relative_url: "paddle/PP-OCRv5/rec/ch_PP-OCRv5_rec_server/ppocrv5_dict.txt",
        sha256: "d1979e9f794c464c0d2e0b70a7fe14dd978e9dc644c0e71f14158cdf8342af1b",
    },
];

pub fn rapid_package(id: &str) -> Option<&'static [RapidOcrDownload; 4]> {
    match id {
        RAPID_DEFAULT => Some(&RAPID_BASE_FILES),
        RAPID_V6_MEDIUM => Some(&RAPID_V6_MEDIUM_FILES),
        RAPID_V5_SERVER => Some(&RAPID_V5_SERVER_FILES),
        RAPID_V5_KOREAN => Some(&RAPID_V5_KOREAN_FILES),
        RAPID_V5_TH => Some(&RAPID_V5_TH_FILES),
        RAPID_V5_ARABIC => Some(&RAPID_V5_ARABIC_FILES),
        RAPID_V5_CYRILLIC => Some(&RAPID_V5_CYRILLIC_FILES),
        RAPID_V5_ESLAV => Some(&RAPID_V5_ESLAV_FILES),
        _ => None,
    }
}

impl ModelPoolCatalog {
    pub fn default_assets() -> Vec<ModelAsset> {
        vec![
            free("google-free", "Google 免费翻译", "自动识别原文语言，无需密钥。", Some("推荐"), Some(249)),
            free("bing-free", "Bing 免费翻译", "通过必应翻译常用语种，无需密钥。", Some("最快"), Some(179)),
            free("volcengine-free", "火山翻译 免费版", "国内直连，自动识别原文语言，无需密钥。", Some("国内直连"), Some(50)),
            free("youdao-free", "有道翻译 免费版", "国内直连，支持中文与英/日/韩/法/俄/西互译，中文译文为简体。", Some("国内直连"), Some(7)),
            free("yandex-free", "Yandex 免费翻译", "通过 Yandex 翻译多种语言，无需密钥。", Some("多语种"), Some(95)),
            free("mymemory-free", "MyMemory 免费翻译", "公开免费翻译接口，按本机 IP 匿名每日 5,000 字符额度，无需密钥。", Some("免费公开"), Some(100)),
            free("deeplx", "DeepLX 免费端点", "连接自己的 DeepLX 服务。", None, None),
            free("libretranslate", "LibreTranslate", "连接自托管的开源翻译服务。", None, None),
            ModelAsset {
                badge: Some("本机".into()),
                quality_summary: "取决于本机模型".into(),
                ..built_in("mtranserver", "MTranServer 本机/自托管", "连接本机运行的 MTranServer。", LocalExternal, NeedsConfiguration)
            },
            managed("local-qwen25-1.5b", "Qwen2.5-1.5B 轻量翻译", "在本机离线翻译，适合短文。", 1117320736,
                hub("Qwen/Qwen2.5-1.5B-Instruct-GGUF", "91cad51170dc346986eccefdc2dd33a9da36ead9", "qwen2.5-1.5b-instruct-q4_k_m.gguf",
                    "6a1a2eb6d15622bf3c96857206351ba97e1af16c30d7a74ee38970e434e9407e"), Some("推荐")),
            managed(HY_MT, "HY-MT 1.8B 专用翻译", "面向机器翻译的轻量本地模型。", 1133080512,
                hub("tencent/HY-MT1.5-1.8B-GGUF", "265b2e615a7dc9b06c435dc878829ad99a512ba2", "HY-MT1.5-1.8B-Q4_K_M.gguf",
                    "4383ac0c3c8e476de98ff979c2a3f069f8c4fb385e7860cf2d28da896cc477c7"), Some("轻量")),
            managed("local-qwen25-3b", "Qwen2.5-3B 高质翻译", "更大的通用多语言模型。", 2104932768,
                hub("Qwen/Qwen2.5-3B-Instruct-GGUF", "7dabda4d13d513e3e842b20f0d435c732f172cbe", "qwen2.5-3b-instruct-q4_k_m.gguf",
                    "626b4a6678b86442240e33df819e00132d3ba7dddfe1cdc4fbb18e0a9615c62d"), None),
            managed(HY_MT_7B, "HY-MT 1.5 7B 专用高质翻译", "腾讯混元 7B 专用机器翻译模型（33 语种），精度大幅优于 1.8B；建议 8 GB 显存或 16 GB 内存。", 4624649312,
                hub("tencent/HY-MT1.5-7B-GGUF", "126325496bc8e3575f1d8615b8ca951d8483f206", "HY-MT1.5-7B-Q4_K_M.gguf",
                    "fc87637e4dd29547811a28170770c2ac17725fb7690b7c4aafa4f463c3e77568"), Some("专用高质")),
            managed(QWEN3_8B, "Qwen3-8B 多语种高质翻译", "阿里通义千问 8B 离线模型，中英日韩欧语境理解强；建议 8 GB 显存或 16 GB 内存。", 5027783488,
                hub("Qwen/Qwen3-8B-GGUF", "7c41481f57cb95916b40956ab2f0b139b296d974", "Qwen3-8B-Q4_K_M.gguf",
                    "d98cdcbd03e17ce47681435b5150e34c1417f50b5c0019dd560e4882c5745785"), Some("8B 均衡")),
            managed(GEMMA2_9B, "Gemma 2 9B 流畅多语翻译", "Google 9B 多语言模型，译文自然流畅，适合长文与欧语互译；建议 16 GB 内存。", 5761057728,
                hub("bartowski/gemma-2-9b-it-GGUF", "d731033f3dc4018261fd39896e50984d398b4ac5", "gemma-2-9b-it-Q4_K_M.gguf",
                    "13b2a7b4115bbd0900162edcebe476da1ba1fc24e718e8b40d32f6e300f56dfe"), Some("9B 流畅")),
            managed(TRANSLATEGEMMA_12B, "TranslateGemma 12B 旗舰专译", "Google 12B 专用翻译大模型（55 语种），本地最高精度档；建议 16–32 GB 内存。", 7300794112,
                hub("mradermacher/translategemma-12b-it-GGUF", "41d7c8aa650b26791225ad9d0597e674e680da96", "translategemma-12b-it.Q4_K_M.gguf",
                    "b7aac4b4be7ab0c49b6556c29c4467e74313df7f1e95d9f9676bb2adf0afa528"), Some("12B 旗舰")),
            vision(QWEN3_VL_2B, "Qwen3-VL 2B Instruct", "轻量截图翻译，可用 CPU 运行。", "轻量"),
            vision(QWEN3_VL_4B, "Qwen3-VL 4B Instruct", "均衡截图翻译，建议 6–8 GB 显存。", "视觉推荐"),
            vision(QWEN3_VL_8B, "Qwen3-VL 8B Instruct", "高精度截图翻译，建议 12 GB 以上显存。", "高精度"),
            vision(HUNYUAN_OCR, "HunyuanOCR 1B", "轻量图片文字翻译，适合 CPU。", "视觉"),
            vision(TRANSLATEGEMMA_4B, "TranslateGemma 4B IT", "55 语种专用翻译，支持文字和截图。", "图文"),
            cloud("openai-compatible", "OpenAI 兼容接口", None, "使用兼容 Chat Completions 的模型，需填个人密钥。"),
            cloud("deepl", "DeepL API", None, "使用 DeepL Free 或 Pro 凭据，需填个人密钥。"),
            cloud("aliyun", "阿里云机器翻译", Some("https://mt.cn-hangzhou.aliyuncs.com"), "阿里云通用版机器翻译，需填个人密钥（官方含每月免费额度）。"),
            cloud("baidu", "百度翻译", Some("https://fanyi-api.baidu.com"), "百度通用文本翻译，需填个人密钥（官方含每月免费额度）。"),
            cloud("volcengine", "火山翻译", Some("https://translate.volcengineapi.com"), "火山引擎机器翻译，需填个人密钥（官方含每月免费额度）。"),
            cloud("youdao", "有道智云", Some("https://openapi.youdao.com"), "有道文本翻译服务，需填个人密钥（官方提供新用户免费体验额度）。"),
            cloud("tencent-tmt", "腾讯云翻译 (TMT)", Some("https://tmt.tencentcloudapi.com"), "腾讯云通用文本翻译（需填个人密钥）。"),
            cloud("niutrans", "小牛翻译 (NiuTrans)", Some("https://api.niutrans.com"), "小牛通用文本翻译，需填个人密钥（官方含每日 20 万字符免费额度）。"),
            cloud("azure-translator", "Azure 翻译", Some("https://api.cognitive.microsofttranslator.com"), "Azure Translator 文本翻译，需填个人密钥。"),
            ModelAsset {
                remote_model_name: Some("claude-sonnet-5-5".into()),
                ..cloud("anthropic", "Anthropic Claude", Some("https://api.anthropic.com"), "通过 Anthropic Messages API 翻译，需填个人密钥。")
            },
            ModelAsset {
                is_mandatory: true,
                is_recommended: true,
                size_bytes: Some(RAPID_BASE_FILES.iter().map(|file| file.size).sum()),
                ..built_in(RAPID_DEFAULT, "RapidOCR 本地离线 (PP-OCRv6)", "标准均衡版，适合日常截图与文档文字识别，完全离线。", LocalManaged, NotInstalled)
            },
            ModelAsset {
                is_recommended: true,
                badge: Some("高精度推荐".into()),
                size_bytes: Some(RAPID_V6_MEDIUM_FILES.iter().map(|file| file.size).sum()),
                ..built_in(RAPID_V6_MEDIUM, "RapidOCR 高精度版 (PP-OCRv6 medium)", "大参数检测器 + 多语种识别器，小字与复杂背景更准确，完全离线。", LocalManaged, NotInstalled)
            },
            ModelAsset {
                size_bytes: Some(RAPID_V5_SERVER_FILES.iter().map(|file| file.size).sum()),
                ..built_in(RAPID_V5_SERVER, "RapidOCR 服务端版 (PP-OCRv5 server)", "服务端大参数检测与识别模型，适用于密集中文、生僻字与复杂排版，完全离线。", LocalManaged, NotInstalled)
            },
            ModelAsset {
                size_bytes: Some(0),
                ..built_in(WINDOWS_NATIVE_OCR, WINDOWS_NATIVE_OCR_NAME, "使用 Windows 已安装的识别语言。", LocalExternal, Ready)
            },
            ModelAsset {
                size_bytes: Some(RAPID_V6_MEDIUM_FILES[2].size),
                download: Some(ModelDownloadSource {
                    mirror_url: Some("https://huggingface.co/haotruong-hitlab/pp-ocrv6-medium-onnx/resolve/0016648bab303b6ff0d3737a5916388c7f88593c/PP-OCRv6_rec_medium.onnx".into()),
                    ..RAPID_V6_MEDIUM_FILES[2].source()
                }),
                ..built_in(RAPID_MULTILANG, "RapidOCR 多语种扩展包", "使用 PP-OCRv6 medium 多语种识别模型，共用基础包的检测器和字典。", LocalManaged, NotInstalled)
            },
            script(RAPID_V5_KOREAN, "PP-OCRv5 韩语", "离线识别韩语，共用标准版检测器和方向分类器。"),
            script(RAPID_V5_TH, "PP-OCRv5 泰语", "离线识别泰语，共用标准版检测器和方向分类器。"),
            script(RAPID_V5_ARABIC, "PP-OCRv5 阿拉伯文", "离线识别阿拉伯文，共用标准版检测器和方向分类器。"),
            script(RAPID_V5_CYRILLIC, "PP-OCRv5 西里尔文", "离线识别西里尔文，共用标准版检测器和方向分类器。"),
            script(RAPID_V5_ESLAV, "PP-OCRv5 东斯拉夫语", "离线识别东斯拉夫语，共用标准版检测器和方向分类器。"),
            cloud("cloud-vision-ocr", "云端视觉 OCR (OpenAI 多模态)", None, "通过视觉模型识别图中文字，需填个人密钥。"),
            cloud("baidu-ocr", "百度高精度含位置 OCR", Some("https://aip.baidubce.com"), "返回精确行坐标，适合截图原位译图；需填个人密钥（官方提供免费试用额度）。"),
            cloud("tencent-ocr", "腾讯云通用印刷体 OCR", Some("https://ocr.tencentcloudapi.com"), "返回精确四点坐标，支持多语种排版；需填个人密钥（官方含每月免费额度）。"),
            cloud("aliyun-ocr", "阿里云通用文字识别", Some("https://ocr-api.cn-hangzhou.aliyuncs.com"), "返回高精度多边形文字坐标；需填个人密钥（官方提供免费试用额度）。"),
            cloud("youdao-ocr", "有道智云通用 OCR", Some("https://openapi.youdao.com"), "返回逐行四点坐标，支持中英日韩，需填个人密钥。"),
            cloud("google-vision-ocr", "Google Cloud Vision OCR", Some("https://vision.googleapis.com"), "海外多语种识别标杆，返回精确四点坐标，需填个人密钥。"),
            cloud("ocr-space", "OCR.space 在线 OCR", Some("https://api.ocr.space"), "需填个人免费 API Key（每月 25,000 次免费），返回逐行文字坐标。"),
        ]
    }
}

fn built_in(
    id: &str,
    name: &str,
    description: &str,
    source: ModelSource,
    state: ModelInstallState,
) -> ModelAsset {
    let provider =
        ProviderRegistry::get(id).expect("every built-in model has a registered provider");
    ModelAsset {
        id: id.into(),
        kind: provider.kind,
        source,
        name: name.into(),
        provider_key: provider.key.into(),
        description: description.into(),
        badge: None,
        estimated_latency_label: if matches!(source, Cloud | Free) {
            "取决于网络"
        } else {
            "取决于设备"
        }
        .into(),
        quality_summary: description.into(),
        language_count: None,
        size_bytes: None,
        install_state: state,
        local_file_path: None,
        endpoint: provider.default_endpoint.map(str::to_owned),
        remote_model_name: None,
        image_input: None,
        requires_api_key: source == Cloud,
        has_configured_secret: false,
        is_built_in: true,
        is_mandatory: false,
        is_recommended: false,
        download: None,
    }
}

fn free(
    id: &str,
    name: &str,
    description: &str,
    badge: Option<&str>,
    language_count: Option<u32>,
) -> ModelAsset {
    ModelAsset {
        badge: badge.map(str::to_owned),
        language_count,
        is_recommended: badge.is_some(),
        ..built_in(
            id,
            name,
            description,
            Free,
            if badge.is_some() {
                Ready
            } else {
                NeedsConfiguration
            },
        )
    }
}

fn cloud(id: &str, name: &str, endpoint: Option<&str>, description: &str) -> ModelAsset {
    let mut asset = built_in(id, name, description, Cloud, NeedsConfiguration);
    if asset.kind == Translation {
        asset.badge = Some("云端".into());
    }
    if let Some(endpoint) = endpoint {
        asset.endpoint = Some(endpoint.into());
    }
    asset
}

fn managed(
    id: &str,
    name: &str,
    description: &str,
    size: u64,
    download: ModelDownloadSource,
    badge: Option<&str>,
) -> ModelAsset {
    ModelAsset {
        id: id.into(),
        badge: badge.map(str::to_owned),
        size_bytes: Some(size),
        is_recommended: badge == Some("推荐"),
        download: Some(download),
        ..built_in("local-gguf", name, description, LocalManaged, NotInstalled)
    }
}

fn hub(repo: &str, revision: &str, file: &str, sha256: &str) -> ModelDownloadSource {
    let path = format!("/{repo}/resolve/{revision}/{file}");
    ModelDownloadSource {
        file_name: file.into(),
        primary_url: format!("https://huggingface.co{path}"),
        sha256: sha256.into(),
        mirror_url: Some(format!("https://hf-mirror.com{path}")),
    }
}

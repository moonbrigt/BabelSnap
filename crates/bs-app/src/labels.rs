use bs_core::{ModelAsset, ModelSource};

pub fn english_builtin(id: &str) -> Option<(&'static str, &'static str)> {
    Some(match id {
        "google-free" => (
            "Google Translate",
            "Detects the source language automatically. No API key required.",
        ),
        "bing-free" => (
            "Bing Translator",
            "Translate common languages without an API key.",
        ),
        "volcengine-free" => (
            "Volcengine Translate (Free)",
            "Direct mainland access with auto language detection. No API key required.",
        ),
        "youdao-free" => (
            "Youdao Translate (Free)",
            "Direct mainland access for Chinese to/from EN/JA/KO/FR/RU/ES. Chinese output is simplified.",
        ),
        "yandex-free" => (
            "Yandex Translate",
            "Translate across many languages without an API key.",
        ),
        "mymemory-free" => (
            "MyMemory Translate (Free)",
            "Public free translation API (5,000 chars/day per IP, anonymous). No API key required.",
        ),
        "deeplx" => ("DeepLX endpoint", "Connect to your own DeepLX server."),
        "libretranslate" => (
            "LibreTranslate",
            "Connect a self-hosted open-source translation service.",
        ),
        "mtranserver" => ("MTranServer", "Connect to a locally hosted MTranServer."),
        "local-qwen25-1.5b" => ("Qwen2.5-1.5B", "A compact offline model for shorter texts."),
        "local-hymt-1.8b" => (
            "HY-MT 1.8B",
            "A lightweight model trained for machine translation.",
        ),
        "local-qwen25-3b" => (
            "Qwen2.5-3B",
            "A larger multilingual model for local translation.",
        ),
        "local-hymt-7b" => (
            "HY-MT 1.5 7B",
            "Tencent translation model for 33 languages. We recommend 8 GB VRAM or 16 GB RAM.",
        ),
        "local-qwen3-8b" => (
            "Qwen3-8B",
            "Multilingual model for Asian and European languages. We recommend 8 GB VRAM or 16 GB RAM.",
        ),
        "local-gemma2-9b" => (
            "Gemma 2 9B",
            "For long texts and fluent translation between European languages. We recommend 16 GB RAM.",
        ),
        "local-translategemma-12b" => (
            "TranslateGemma 12B",
            "Google translation model for 55 languages. We recommend 16–32 GB RAM.",
        ),
        "local-qwen3-vl-2b" => (
            "Qwen3-VL 2B Instruct",
            "Lightweight vision translation for CPU use.",
        ),
        "local-qwen3-vl-4b" => (
            "Qwen3-VL 4B Instruct",
            "Recommended for vision translation with 6–8 GB VRAM.",
        ),
        "local-qwen3-vl-8b" => (
            "Qwen3-VL 8B Instruct",
            "High-accuracy vision translation for 12 GB VRAM or more.",
        ),
        "local-hunyuanocr-1b" => (
            "HunyuanOCR 1B",
            "Lightweight screenshot translation for CPUs.",
        ),
        "local-translategemma-4b" => (
            "TranslateGemma 4B IT",
            "Translate text or screenshots in 55 languages.",
        ),
        "openai-compatible" => (
            "OpenAI-compatible API",
            "Use a model that supports Chat Completions.",
        ),
        "deepl" => ("DeepL API", "Use your DeepL Free or Pro credentials."),
        "aliyun" => (
            "Alibaba Cloud MT",
            "General-purpose machine translation. Uses your own API key and includes a monthly free quota.",
        ),
        "baidu" => (
            "Baidu Translate",
            "General-purpose text translation. Uses your own API key and includes a monthly free quota.",
        ),
        "volcengine" => (
            "Volcengine Translate",
            "Machine translation. Uses your own API key and includes a monthly free quota.",
        ),
        "youdao" => (
            "Youdao Translation",
            "Text translation. Uses your own API key. New users receive free trial credit.",
        ),
        "tencent-tmt" => (
            "Tencent Cloud TMT",
            "General-purpose text translation using your own Tencent Cloud credentials.",
        ),
        "niutrans" => (
            "NiuTrans",
            "General-purpose text translation. Uses your own API key and includes 200,000 free characters per day.",
        ),
        "azure-translator" => ("Azure Translator", "Translate text with Azure Translator."),
        "anthropic" => (
            "Anthropic Claude",
            "Translate text through the Anthropic Messages API.",
        ),
        "rapidocr-default" => (
            "RapidOCR offline (PP-OCRv6)",
            "Balanced offline recognition for everyday screenshots and documents.",
        ),
        "rapidocr-v6-medium" => (
            "RapidOCR high accuracy (PP-OCRv6 medium)",
            "A larger detector and multilingual recognizer for small text and complex backgrounds. Runs offline.",
        ),
        "rapidocr-v5-server" => (
            "RapidOCR (PP-OCRv5 server)",
            "Server-size offline detection and recognition for dense Chinese text, rare characters and complex layouts.",
        ),
        "windows-native-ocr" => (
            "Windows OCR",
            "Use recognition languages installed on this device.",
        ),
        "rapidocr-multilang" => (
            "RapidOCR language pack",
            "Add languages to the local OCR engine.",
        ),
        "rapidocr-v5-korean" => (
            "PP-OCRv5 Korean",
            "Offline Korean recognition with the shared detector and classifier.",
        ),
        "rapidocr-v5-th" => (
            "PP-OCRv5 Thai",
            "Offline Thai recognition with the shared detector and classifier.",
        ),
        "rapidocr-v5-arabic" => (
            "PP-OCRv5 Arabic",
            "Offline Arabic recognition with the shared detector and classifier.",
        ),
        "rapidocr-v5-cyrillic" => (
            "PP-OCRv5 Cyrillic",
            "Offline Cyrillic recognition with the shared detector and classifier.",
        ),
        "rapidocr-v5-eslav" => (
            "PP-OCRv5 East Slavic",
            "Offline East Slavic recognition with the shared detector and classifier.",
        ),
        "cloud-vision-ocr" => (
            "Cloud vision OCR",
            "Read text in images with a multimodal API.",
        ),
        "baidu-ocr" => (
            "Baidu High-Accuracy OCR",
            "Returns precise line coordinates for in-place screenshot translation. Uses your own API key. A free trial quota is available.",
        ),
        "tencent-ocr" => (
            "Tencent Cloud General OCR",
            "Returns precise four-corner coordinates for multilingual layouts. Uses your own API key and includes a monthly free quota.",
        ),
        "aliyun-ocr" => (
            "Alibaba Cloud General OCR",
            "Returns precise polygon coordinates for recognized text. Uses your own API key. A free trial quota is available.",
        ),
        "youdao-ocr" => (
            "Youdao Cloud OCR",
            "Returns four-corner line coordinates for Chinese, English, Japanese, and Korean.",
        ),
        "google-vision-ocr" => (
            "Google Cloud Vision OCR",
            "Reads multilingual text with four-corner coordinates.",
        ),
        "ocr-space" => (
            "OCR.space",
            "Returns line coordinates. Uses your own free API key, which includes 25,000 free requests per month.",
        ),
        _ => return None,
    })
}

pub fn model_name(asset: &ModelAsset, english: bool) -> &str {
    if english && let Some((name, _)) = english_builtin(&asset.id) {
        return name;
    }
    &asset.name
}

pub fn description(asset: &ModelAsset, english: bool) -> &str {
    if english && let Some((_, description)) = english_builtin(&asset.id) {
        return description;
    }
    if asset.is_built_in {
        return &asset.description;
    }
    match (asset.source, english) {
        (ModelSource::LocalExternal, true) => "Runs through a compatible local endpoint.",
        (ModelSource::LocalExternal, false) => "通过本机兼容服务运行。",
        (_, true) => "Uses your own API credentials.",
        (_, false) => "使用个人 API 凭据。",
    }
}

pub fn badge(label: &str, english: bool) -> &str {
    if !english {
        return label;
    }
    match label {
        "推荐" => "Recommended",
        "高精度推荐" | "视觉推荐" => "Recommended",
        "高精度" => "High accuracy",
        "视觉" => "Vision",
        "图文" => "Text + vision",
        "最快" => "Fastest",
        "多语种" => "Multilingual",
        "轻量" => "Lightweight",
        "专用高质" => "Specialist",
        "8B 均衡" => "8B Balanced",
        "9B 流畅" => "9B Fluent",
        "12B 旗舰" => "12B Flagship",
        "默认必选" => "Required",
        "默认" => "Default",
        "云端" => "Cloud",
        "本机" => "Local",
        "国内直连" => "Mainland",
        "免费公开" => "Public Free",
        _ => label,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn all_builtin_assets_have_english_labels() {
        for asset in bs_core::ModelPoolCatalog::default_assets() {
            assert!(super::english_builtin(&asset.id).is_some(), "{}", asset.id);
        }
    }
}

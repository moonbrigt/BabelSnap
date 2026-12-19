use super::*;
pub const RAPID_V5_KOREAN: &str = "rapidocr-v5-korean";
pub(super) const RAPID_V5_KOREAN_FILES: [RapidOcrDownload; 4] = [
    RAPID_BASE_FILES[0],
    RAPID_BASE_FILES[1],
    RapidOcrDownload {
        file_name: "korean_PP-OCRv5_rec_mobile.onnx",
        relative_url: "onnx/PP-OCRv5/rec/korean_PP-OCRv5_rec_mobile.onnx",
        size: 13_488_748,
        sha256: "cd6e2ea50f6943ca7271eb8c56a877a5a90720b7047fe9c41a2e541a25773c9b",
    },
    RapidOcrDownload {
        file_name: "ppocrv5_korean_dict.txt",
        relative_url: "paddle/PP-OCRv5/rec/korean_PP-OCRv5_rec_mobile/ppocrv5_korean_dict.txt",
        size: 47_451,
        sha256: "a88071c68c01707489baa79ebe0405b7beb5cca229f4fc94cc3ef992328802d7",
    },
];
pub const RAPID_V5_TH: &str = "rapidocr-v5-th";
pub(super) const RAPID_V5_TH_FILES: [RapidOcrDownload; 4] = [
    RAPID_BASE_FILES[0],
    RAPID_BASE_FILES[1],
    RapidOcrDownload {
        file_name: "th_PP-OCRv5_rec_mobile.onnx",
        relative_url: "onnx/PP-OCRv5/rec/th_PP-OCRv5_rec_mobile.onnx",
        size: 7_915_294,
        sha256: "de541dd83161c241ff426f7ecfd602a0ba77d686cf3ab9a6c255ea82fd08006e",
    },
    RapidOcrDownload {
        file_name: "ppocrv5_th_dict.txt",
        relative_url: "paddle/PP-OCRv5/rec/th_PP-OCRv5_rec_mobile/ppocrv5_th_dict.txt",
        size: 1_767,
        sha256: "57f5406f94bb6688fb7077f7be65f08bbd71cecf48c01ea26c522cb5c4836b7a",
    },
];
pub const RAPID_V5_ARABIC: &str = "rapidocr-v5-arabic";
pub(super) const RAPID_V5_ARABIC_FILES: [RapidOcrDownload; 4] = [
    RAPID_BASE_FILES[0],
    RAPID_BASE_FILES[1],
    RapidOcrDownload {
        file_name: "arabic_PP-OCRv5_rec_mobile.onnx",
        relative_url: "onnx/PP-OCRv5/rec/arabic_PP-OCRv5_rec_mobile.onnx",
        size: 8_023_828,
        sha256: "c1192e632d0baa9146ae5b756a0e635e3dc63c1733737ebfd1629e87144e9295",
    },
    RapidOcrDownload {
        file_name: "ppocrv5_arabic_dict.txt",
        relative_url: "paddle/PP-OCRv5/rec/arabic_PP-OCRv5_rec_mobile/ppocrv5_arabic_dict.txt",
        size: 2_369,
        sha256: "7f92f7dbb9b75a4787a83bfb4f6d14a8ab515525130c9d40a9036f61cf6999e9",
    },
];
pub const RAPID_V5_CYRILLIC: &str = "rapidocr-v5-cyrillic";
pub(super) const RAPID_V5_CYRILLIC_FILES: [RapidOcrDownload; 4] = [
    RAPID_BASE_FILES[0],
    RAPID_BASE_FILES[1],
    RapidOcrDownload {
        file_name: "cyrillic_PP-OCRv5_rec_mobile.onnx",
        relative_url: "onnx/PP-OCRv5/rec/cyrillic_PP-OCRv5_rec_mobile.onnx",
        size: 8_074_092,
        sha256: "90f761b4bfcce0c8c561c0cb5c887b0971d3ec01c32164bdf7374a35b0982711",
    },
    RapidOcrDownload {
        file_name: "ppocrv5_cyrillic_dict.txt",
        relative_url: "paddle/PP-OCRv5/rec/cyrillic_PP-OCRv5_rec_mobile/ppocrv5_cyrillic_dict.txt",
        size: 2_781,
        sha256: "db40aa52ceb112055be80c694afdf655d5d2c4f7873704524cc16a447ca913ba",
    },
];
pub const RAPID_V5_ESLAV: &str = "rapidocr-v5-eslav";
pub(super) const RAPID_V5_ESLAV_FILES: [RapidOcrDownload; 4] = [
    RAPID_BASE_FILES[0],
    RAPID_BASE_FILES[1],
    RapidOcrDownload {
        file_name: "eslav_PP-OCRv5_rec_mobile.onnx",
        relative_url: "onnx/PP-OCRv5/rec/eslav_PP-OCRv5_rec_mobile.onnx",
        size: 7_911_802,
        sha256: "08705d6721849b1347d26187f15a5e362c431963a2a62bfff4feac578c489aab",
    },
    RapidOcrDownload {
        file_name: "ppocrv5_eslav_dict.txt",
        relative_url: "paddle/PP-OCRv5/rec/eslav_PP-OCRv5_rec_mobile/ppocrv5_eslav_dict.txt",
        size: 1_663,
        sha256: "3e95f1581557162870cacdba5af91a4c6be2890710d395b0c3c7578e7ee5e6eb",
    },
];
pub(super) fn script(id: &str, name: &str, description: &str) -> ModelAsset {
    ModelAsset {
        size_bytes: Some(
            rapid_package(id)
                .expect("built-in script")
                .iter()
                .map(|f| f.size)
                .sum(),
        ),
        ..built_in(id, name, description, LocalManaged, NotInstalled)
    }
}

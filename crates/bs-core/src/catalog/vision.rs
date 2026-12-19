use super::*;

#[derive(Debug, Clone, Copy)]
pub struct VisionFile {
    pub name: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct VisionPackage {
    pub repo: &'static str,
    pub revision: &'static str,
    pub model: VisionFile,
    pub projector: VisionFile,
}

impl VisionPackage {
    pub fn sources(&self) -> [(ModelDownloadSource, u64); 2] {
        [self.model, self.projector].map(|file| {
            (
                ModelDownloadSource {
                    primary_url: format!(
                        "https://huggingface.co/{}/resolve/{}/{}",
                        self.repo, self.revision, file.name
                    ),
                    file_name: file.name.into(),
                    sha256: file.sha256.into(),
                    mirror_url: None,
                },
                file.size,
            )
        })
    }
}

pub const QWEN3_VL_2B: &str = "local-qwen3-vl-2b";
const QWEN3_VL_2B_FILES: VisionPackage = VisionPackage {
    repo: "Qwen/Qwen3-VL-2B-Instruct-GGUF",
    revision: "52d6c8ffea26cc873ac5ad116f8631268d7eb503",
    model: VisionFile {
        name: "Qwen3VL-2B-Instruct-Q4_K_M.gguf",
        size: 1_107_409_952,
        sha256: "089d75c52f4b7ffc56ba998ffc50aae89fcafc755f9e7208aacca281dca6c2ae",
    },
    projector: VisionFile {
        name: "mmproj-Qwen3VL-2B-Instruct-F16.gguf",
        size: 819_394_848,
        sha256: "c3d5afbef5287953acd57b4043d2269456e5761a4eaccb3b71b062996970aea5",
    },
};
pub const QWEN3_VL_4B: &str = "local-qwen3-vl-4b";
const QWEN3_VL_4B_FILES: VisionPackage = VisionPackage {
    repo: "Qwen/Qwen3-VL-4B-Instruct-GGUF",
    revision: "1cd86afb9a95c410a6038ab3b40d8b578c892266",
    model: VisionFile {
        name: "Qwen3VL-4B-Instruct-Q4_K_M.gguf",
        size: 2_497_281_664,
        sha256: "66358cb18bb6b3b1b6675aa412c7a88ef01d228f481184d13668e5201c730a0a",
    },
    projector: VisionFile {
        name: "mmproj-Qwen3VL-4B-Instruct-F16.gguf",
        size: 836_180_256,
        sha256: "256f3a43bd4205ffef48d6b92715e1e70b5b0e9aef06522584967513a9985331",
    },
};
pub const QWEN3_VL_8B: &str = "local-qwen3-vl-8b";
const QWEN3_VL_8B_FILES: VisionPackage = VisionPackage {
    repo: "Qwen/Qwen3-VL-8B-Instruct-GGUF",
    revision: "f982a07559d4a2f6c8744d840bf6fccab30eea96",
    model: VisionFile {
        name: "Qwen3VL-8B-Instruct-Q4_K_M.gguf",
        size: 5_027_784_800,
        sha256: "67d1659bfe71b89d50b45a4ad1a9e5b997e5bb16ce5da66a6a6167abd569e9e2",
    },
    projector: VisionFile {
        name: "mmproj-Qwen3VL-8B-Instruct-F16.gguf",
        size: 1_159_029_824,
        sha256: "ca524100ebf825c9a870db1c580d03879e0da0ab2541697e2458e64891cf9d38",
    },
};
pub const HUNYUAN_OCR: &str = "local-hunyuanocr-1b";
const HUNYUAN_OCR_FILES: VisionPackage = VisionPackage {
    repo: "ggml-org/HunyuanOCR-GGUF",
    revision: "8e070c9ad79e4ca97a9b4daa2f1ce17e8759afb1",
    model: VisionFile {
        name: "HunyuanOCR-Q8_0.gguf",
        size: 577_949_408,
        sha256: "cdafc794cafeae377868d7a40a70e282a737e39abe77c0d8b73614447b364a21",
    },
    projector: VisionFile {
        name: "mmproj-HunyuanOCR-Q8_0.gguf",
        size: 732_938_240,
        sha256: "b77913164ff73d4c0dc4d994e236ed72bacbbe5c5db1ec9b2828627b46c32804",
    },
};
pub const TRANSLATEGEMMA_4B: &str = "local-translategemma-4b";
const TRANSLATEGEMMA_4B_FILES: VisionPackage = VisionPackage {
    repo: "mradermacher/translategemma-4b-it-GGUF",
    revision: "d37868f759d2f817a43d28dd80cf9f982ffa62fd",
    model: VisionFile {
        name: "translategemma-4b-it.Q4_K_M.gguf",
        size: 2_489_909_760,
        sha256: "81200d03e843d2ec1ece6eeafe7d13cb6e5211e1fcd336ade55790b683a08330",
    },
    projector: VisionFile {
        name: "translategemma-4b-it.mmproj-f16.gguf",
        size: 851_251_520,
        sha256: "515cde60e7efe77c48ee369f1ea4c2f1f46f37453efbfb4b87e58d15ac6af07c",
    },
};
pub fn vision_package(id: &str) -> Option<&'static VisionPackage> {
    match id {
        QWEN3_VL_2B => Some(&QWEN3_VL_2B_FILES),
        QWEN3_VL_4B => Some(&QWEN3_VL_4B_FILES),
        QWEN3_VL_8B => Some(&QWEN3_VL_8B_FILES),
        HUNYUAN_OCR => Some(&HUNYUAN_OCR_FILES),
        TRANSLATEGEMMA_4B => Some(&TRANSLATEGEMMA_4B_FILES),
        _ => None,
    }
}
pub(super) fn vision(id: &str, name: &str, description: &str, badge: &str) -> ModelAsset {
    let package = vision_package(id).expect("built-in vision model");
    ModelAsset {
        id: id.into(),
        badge: Some(badge.into()),
        size_bytes: Some(package.model.size + package.projector.size),
        image_input: Some(true),
        is_recommended: id == QWEN3_VL_4B,
        ..built_in("local-gguf", name, description, LocalManaged, NotInstalled)
    }
}

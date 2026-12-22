//! The models this layer knows, where they come from, and their licences.
//!
//! Models are files beside the server, never part of the binary or the
//! image: `enoiko photos fetch-models` downloads them, checked against the
//! digests below. A set's `id` is stored with every result, so choosing
//! another set re-indexes instead of comparing vectors of different spaces.

/// sentence-transformers' text encoder for CLIP ViT-B/32, at one revision.
macro_rules! multilingual {
    () => {
        "https://huggingface.co/sentence-transformers/clip-ViT-B-32-multilingual-v1/resolve/58edf8cada9e398793dca955574a48cbb7f18be2/"
    };
}

/// One file of a set: its name in the model directory, its origin, digest.
#[derive(Debug, Clone, Copy)]
pub struct ModelFile {
    pub name: &'static str,
    pub url: &'static str,
    /// For a file inside a ZIP archive: its name there. The digest is that
    /// of the unpacked file.
    pub member: Option<&'static str>,
    pub sha256: &'static str,
    pub bytes: u64,
}

#[derive(Debug, Clone, Copy)]
pub enum TextEncoder {
    /// CLIP's own: answers with the sentence vector.
    Clip,
    /// A sentence-transformers model: the mean of the token vectors, put
    /// into CLIP's space by a matrix.
    MeanAndProjection { projection: ModelFile },
}

#[derive(Debug, Clone, Copy)]
pub struct ClipSet {
    pub id: &'static str,
    /// Sets with the same image encoder understand each other's photos, at
    /// whatever precision its weights are stored.
    pub space: &'static str,
    pub about: &'static str,
    pub licence: &'static str,
    pub dim: usize,
    pub image: ModelFile,
    pub text: ModelFile,
    pub tokenizer: ModelFile,
    pub encoder: TextEncoder,
}

impl ClipSet {
    pub fn files(&self) -> Vec<ModelFile> {
        let mut files = vec![self.image, self.text, self.tokenizer];
        if let TextEncoder::MeanAndProjection { projection } = self.encoder {
            files.push(projection);
        }
        files
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaceKind {
    YunetSface,
    ScrfdArcface,
}

impl FaceKind {
    /// Least detector score that counts as a face. The two detectors'
    /// scores are not on one scale.
    pub fn min_score(self) -> f32 {
        match self {
            Self::YunetSface => 0.75,
            Self::ScrfdArcface => 0.6,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct FaceSet {
    pub id: &'static str,
    pub about: &'static str,
    pub licence: &'static str,
    pub kind: FaceKind,
    pub dim: usize,
    pub detector: ModelFile,
    pub embedder: ModelFile,
}

/// The first one is the default. It has to run on a small machine: a
/// Raspberry Pi, or an Intel J4105, which has no AVX.
pub const CLIP_SETS: &[ClipSet] = &[
    ClipSet {
        id: "clip-vit-b32-multi-small",
        space: "clip-vit-b32",
        about: "CLIP ViT-B/32, 4 bits a weight; queries in 50 languages, 8 bits a weight",
        licence: "MIT and Apache-2.0",
        dim: 512,
        image: ModelFile {
            name: "clip-vit-b32-image-q4.onnx",
            url: "https://huggingface.co/Xenova/clip-vit-base-patch32/resolve/6b7c523703ae26e39be4b03774966f8571c7f523/onnx/vision_model_q4.onnx",
            member: None,
            sha256: "0769eb1d2f6f68927bbfa6e5330df4c4c3c112f89cd43eae28baafa9e6bd34b4",
            bytes: 63_642_858,
        },
        text: ModelFile {
            name: "clip-vit-b32-multilingual-text-u8.onnx",
            url: concat!(multilingual!(), "onnx/model_quint8_avx2.onnx"),
            member: None,
            sha256: "fbc8fbeaa5237d96bd1bf430057c70d34de8334a463e933a5faa305f6caeed9c",
            bytes: 135_377_779,
        },
        tokenizer: ModelFile {
            name: "clip-vit-b32-multilingual-tokenizer.json",
            url: concat!(multilingual!(), "tokenizer.json"),
            member: None,
            sha256: "5b4e1a8171c81dfd666ae40265b9530c6e0b3d53923fe8ac493dcc84229adf81",
            bytes: 1_961_847,
        },
        encoder: TextEncoder::MeanAndProjection {
            projection: ModelFile {
                name: "clip-vit-b32-multilingual-projection.safetensors",
                url: concat!(multilingual!(), "2_Dense/model.safetensors"),
                member: None,
                sha256: "d12568dc7300970a4d3dbb49068ad16cd89b99840b74b026f8e48071e9414f74",
                bytes: 1_572_984,
            },
        },
    },
    ClipSet {
        id: "clip-vit-b32-en",
        space: "clip-vit-b32",
        about: "OpenAI CLIP ViT-B/32 at full precision, English queries",
        licence: "MIT",
        dim: 512,
        image: ModelFile {
            name: "clip-vit-b32-image.onnx",
            url: "https://clip-as-service.s3.us-east-2.amazonaws.com/models-436c69702d61732d53657276696365/onnx/ViT-B-32/visual.onnx",
            member: None,
            sha256: "06395063c0a5c28b1a8d4bd585261501a878c8f52d1216db6c4cbb651f7c13f1",
            bytes: 351_520_836,
        },
        text: ModelFile {
            name: "clip-vit-b32-text.onnx",
            url: "https://clip-as-service.s3.us-east-2.amazonaws.com/models-436c69702d61732d53657276696365/onnx/ViT-B-32/textual.onnx",
            member: None,
            sha256: "0af04c287a3be2570eaef7a1ef896d81c1989602df67a8905941afed589e545e",
            bytes: 254_120_156,
        },
        tokenizer: ModelFile {
            name: "clip-merges.txt.gz",
            url: "https://raw.githubusercontent.com/openai/CLIP/main/clip/bpe_simple_vocab_16e6.txt.gz",
            member: None,
            sha256: "924691ac288e54409236115652ad4aa250f48203de50a9e4722a6ecd48d6804a",
            bytes: 1_356_917,
        },
        encoder: TextEncoder::Clip,
    },
];

const BUFFALO_S: &str =
    "https://github.com/deepinsight/insightface/releases/download/v0.7/buffalo_s.zip";

/// The people service calls two faces the same person from a similarity of
/// 0.5 on. A set whose faces need another bound does not belong here.
pub const FACE_SETS: &[FaceSet] = &[
    FaceSet {
        id: "yunet-sface",
        about: "OpenCV YuNet + SFace",
        licence: "MIT and Apache-2.0",
        kind: FaceKind::YunetSface,
        dim: 128,
        detector: ModelFile {
            name: "yunet.onnx",
            url: "https://media.githubusercontent.com/media/opencv/opencv_zoo/main/models/face_detection_yunet/face_detection_yunet_2023mar.onnx",
            member: None,
            sha256: "8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4",
            bytes: 232_589,
        },
        embedder: ModelFile {
            name: "sface.onnx",
            url: "https://media.githubusercontent.com/media/opencv/opencv_zoo/main/models/face_recognition_sface/face_recognition_sface_2021dec.onnx",
            member: None,
            sha256: "0ba9fbfa01b5270c96627c4ef784da859931e02f04419c829e83484087c34e79",
            bytes: 38_696_353,
        },
    },
    FaceSet {
        id: "insightface-buffalo-s",
        about: "InsightFace SCRFD + ArcFace (buffalo_s)",
        licence: "weights for NON-COMMERCIAL use only",
        kind: FaceKind::ScrfdArcface,
        dim: 512,
        detector: ModelFile {
            name: "det_500m.onnx",
            url: BUFFALO_S,
            member: Some("det_500m.onnx"),
            sha256: "5e4447f50245bbd7966bd6c0fa52938c61474a04ec7def48753668a9d8b4ea3a",
            bytes: 2_524_817,
        },
        embedder: ModelFile {
            name: "w600k_mbf.onnx",
            url: BUFFALO_S,
            member: Some("w600k_mbf.onnx"),
            sha256: "9cc6e4a75f0e2bf0b1aed94578f144d15175f357bdc05e815e5c4a02b319eb4f",
            bytes: 13_616_099,
        },
    },
];

pub fn clip_set(id: &str) -> Option<&'static ClipSet> {
    CLIP_SETS.iter().find(|s| s.id == id)
}

pub fn face_set(id: &str) -> Option<&'static FaceSet> {
    FACE_SETS.iter().find(|s| s.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_stands_for_one_file() {
        // `fetch-models` keeps a file it finds under the name, and two sets
        // can live in one directory.
        let mut seen = std::collections::HashMap::new();
        let faces = FACE_SETS.iter().flat_map(|s| [s.detector, s.embedder]);
        for f in CLIP_SETS.iter().flat_map(ClipSet::files).chain(faces) {
            assert!(f.url.starts_with("https://"), "{}", f.name);
            assert!(f.sha256.len() == 64 && f.bytes > 0, "{}", f.name);
            assert_eq!(*seen.entry(f.name).or_insert(f.sha256), f.sha256);
        }
    }

    #[test]
    fn the_default_models_fit_a_small_machine() {
        let bytes = |files: Vec<ModelFile>| files.iter().map(|f| f.bytes).sum::<u64>();
        let faces = FACE_SETS[0];
        let all = bytes(CLIP_SETS[0].files()) + bytes(vec![faces.detector, faces.embedder]);
        assert!(all < 300_000_000, "{all} bytes to download and load");
    }
}

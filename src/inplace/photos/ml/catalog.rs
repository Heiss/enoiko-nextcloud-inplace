//! The models this layer knows, where they come from, and their licences.
//!
//! Models are files beside the server, never part of the binary or the
//! image: `enoiko photos fetch-models` downloads them, checked against the
//! digests below. A set's `id` is stored with every result, so choosing
//! another set re-indexes instead of comparing vectors of different spaces.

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
    #[expect(
        dead_code,
        reason = "for the multilingual set, not in the catalogue yet"
    )]
    MeanAndProjection { projection: ModelFile },
}

#[derive(Debug, Clone, Copy)]
pub struct ClipSet {
    pub id: &'static str,
    /// Sets with the same image encoder understand each other's photos.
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

pub const CLIP_SETS: &[ClipSet] = &[ClipSet {
    id: "clip-vit-b32-en",
    space: "clip-vit-b32",
    about: "OpenAI CLIP ViT-B/32, English queries",
    licence: "MIT",
    dim: 512,
    image: CLIP_B32_IMAGE,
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
}];

/// Shared by every set whose text encoder speaks ViT-B/32's space.
const CLIP_B32_IMAGE: ModelFile = ModelFile {
    name: "clip-vit-b32-image.onnx",
    url: "https://clip-as-service.s3.us-east-2.amazonaws.com/models-436c69702d61732d53657276696365/onnx/ViT-B-32/visual.onnx",
    member: None,
    sha256: "06395063c0a5c28b1a8d4bd585261501a878c8f52d1216db6c4cbb651f7c13f1",
    bytes: 351_520_836,
};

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

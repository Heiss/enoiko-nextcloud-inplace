//! One ONNX model, run on the CPU by `tract` (pure Rust, no shared library).

use std::path::Path;
use std::sync::Arc;

use tract_onnx::prelude::*;

pub struct Model {
    plan: Arc<TypedRunnableModel>,
    /// For a text encoder: which input is the attention mask.
    mask_input: Vec<bool>,
}

fn text(e: impl std::fmt::Display) -> String {
    format!("{e:#}")
}

impl Model {
    /// An image model with one `1 × 3 × height × width` input.
    pub fn image(path: &Path, height: usize, width: usize) -> Result<Self, String> {
        Self::load(path, &[1, 3, height, width], f32::datum_type())
    }

    /// A text encoder over `len` tokens: ids and, if it has one, a mask.
    pub fn text(path: &Path, len: usize) -> Result<Self, String> {
        Self::load(path, &[1, len], i64::datum_type())
    }

    fn load(path: &Path, shape: &[usize], kind: DatumType) -> Result<Self, String> {
        let named = |e: String| format!("{}: {e}", path.display());
        // Some exporters write shapes with a named batch size into the
        // file, which contradict the fixed shapes set below.
        let mut model = tract_onnx::onnx()
            .with_ignore_output_shapes(true)
            .with_ignore_value_info(true)
            .model_for_path(path)
            .map_err(|e| named(text(e)))?;
        let inputs = model.input_outlets().map_err(text)?.to_vec();
        let mut mask_input = Vec::with_capacity(inputs.len());
        for (i, outlet) in inputs.iter().enumerate() {
            mask_input.push(model.node(outlet.node).name.contains("mask"));
            model = model
                .with_input_fact(i, kind.fact(shape).into())
                .map_err(|e| named(text(e)))?;
        }
        let plan = model
            .into_optimized()
            .and_then(|m| m.into_runnable())
            .map_err(|e| named(text(e)))?;
        Ok(Self { plan, mask_input })
    }

    /// Run on one image tensor (`NCHW`, already normalised for the model).
    pub fn run_image(
        &self,
        height: usize,
        width: usize,
        input: Vec<f32>,
    ) -> Result<Vec<Vec<f32>>, String> {
        let tensor = Tensor::from_shape(&[1, 3, height, width], &input).map_err(text)?;
        self.run(tvec!(tensor.into()))
    }

    /// Run on one token sequence.
    pub fn run_text(&self, ids: &[i64], mask: &[i64]) -> Result<Vec<Vec<f32>>, String> {
        let mut inputs = tvec!();
        for is_mask in &self.mask_input {
            let values = if *is_mask { mask } else { ids };
            let tensor = Tensor::from_shape(&[1, values.len()], values).map_err(text)?;
            inputs.push(tensor.into());
        }
        self.run(inputs)
    }

    fn run(&self, inputs: TVec<TValue>) -> Result<Vec<Vec<f32>>, String> {
        self.plan
            .run(inputs)
            .map_err(text)?
            .iter()
            .map(|t| {
                let floats = t.cast_to::<f32>().map_err(text)?;
                let view = floats.to_plain_array_view::<f32>().map_err(text)?;
                Ok(view.iter().copied().collect())
            })
            .collect()
    }
}

//! The networks a speech model runs, behind a small trait so the decoders
//! can be tested with scripted ones. [`OrtNet`] runs an ONNX file.

use std::path::Path;

use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::{DynValue, TensorRef, ValueType};

#[derive(Clone, Debug, PartialEq)]
pub enum Data {
    F32(Vec<f32>),
    I64(Vec<i64>),
    I32(Vec<i32>),
    Bool(Vec<bool>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tensor {
    pub shape: Vec<i64>,
    pub data: Data,
}

impl Tensor {
    pub fn f32(shape: &[i64], v: Vec<f32>) -> Tensor {
        Tensor {
            shape: shape.to_vec(),
            data: Data::F32(v),
        }
    }

    pub fn i64(shape: &[i64], v: Vec<i64>) -> Tensor {
        Tensor {
            shape: shape.to_vec(),
            data: Data::I64(v),
        }
    }

    pub fn i32(shape: &[i64], v: Vec<i32>) -> Tensor {
        Tensor {
            shape: shape.to_vec(),
            data: Data::I32(v),
        }
    }

    pub fn floats(&self) -> Result<&[f32], String> {
        match &self.data {
            Data::F32(v) => Ok(v),
            _ => Err("expected a float tensor".into()),
        }
    }

    pub fn ints(&self) -> Result<Vec<i64>, String> {
        match &self.data {
            Data::I64(v) => Ok(v.clone()),
            Data::I32(v) => Ok(v.iter().map(|x| i64::from(*x)).collect()),
            _ => Err("expected an integer tensor".into()),
        }
    }
}

/// One ONNX graph: named inputs in, the asked outputs back in that order.
pub trait Net: Send {
    /// An input's declared shape (-1 where it is dynamic), or None.
    fn input_shape(&self, name: &str) -> Option<Vec<i64>>;
    /// The names of the inputs, in the graph's order.
    fn input_names(&self) -> Vec<String>;
    fn run(&mut self, inputs: &[(&str, &Tensor)], outputs: &[&str]) -> Result<Vec<Tensor>, String>;
}

pub struct OrtNet {
    session: Session,
}

impl OrtNet {
    pub fn open(path: &Path, threads: usize) -> Result<OrtNet, String> {
        let err = |e: ort::Error| format!("{}: {e}", path.display());
        let session = Session::builder()
            .map_err(err)?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| err(e.into()))?
            .with_intra_threads(threads)
            .map_err(|e| err(e.into()))?
            .commit_from_file(path)
            .map_err(err)?;
        Ok(OrtNet { session })
    }
}

fn value(t: &Tensor) -> ort::Result<ort::session::SessionInputValue<'_>> {
    let shape = t.shape.clone();
    Ok(match &t.data {
        Data::F32(v) => TensorRef::from_array_view((shape, v.as_slice()))?.into(),
        Data::I64(v) => TensorRef::from_array_view((shape, v.as_slice()))?.into(),
        Data::I32(v) => TensorRef::from_array_view((shape, v.as_slice()))?.into(),
        Data::Bool(v) => TensorRef::from_array_view((shape, v.as_slice()))?.into(),
    })
}

fn tensor(v: &DynValue) -> ort::Result<Tensor> {
    if let Ok((s, d)) = v.try_extract_tensor::<f32>() {
        return Ok(Tensor {
            shape: s.to_vec(),
            data: Data::F32(d.to_vec()),
        });
    }
    if let Ok((s, d)) = v.try_extract_tensor::<i64>() {
        return Ok(Tensor {
            shape: s.to_vec(),
            data: Data::I64(d.to_vec()),
        });
    }
    if let Ok((s, d)) = v.try_extract_tensor::<i32>() {
        return Ok(Tensor {
            shape: s.to_vec(),
            data: Data::I32(d.to_vec()),
        });
    }
    let (s, d) = v.try_extract_tensor::<bool>()?;
    Ok(Tensor {
        shape: s.to_vec(),
        data: Data::Bool(d.to_vec()),
    })
}

impl Net for OrtNet {
    fn input_shape(&self, name: &str) -> Option<Vec<i64>> {
        self.session
            .inputs()
            .iter()
            .find(|i| i.name() == name)
            .and_then(|i| match i.dtype() {
                ValueType::Tensor { shape, .. } => Some(shape.to_vec()),
                _ => None,
            })
    }

    fn input_names(&self) -> Vec<String> {
        self.session.inputs().iter().map(|i| i.name().to_string()).collect()
    }

    fn run(&mut self, inputs: &[(&str, &Tensor)], outputs: &[&str]) -> Result<Vec<Tensor>, String> {
        let mut values = Vec::with_capacity(inputs.len());
        for (name, t) in inputs {
            values.push((std::borrow::Cow::Borrowed(*name), value(t).map_err(|e| e.to_string())?));
        }
        let out = self.session.run(values).map_err(|e| e.to_string())?;
        outputs
            .iter()
            .map(|name| {
                let v = out
                    .get(*name)
                    .ok_or_else(|| format!("the model has no output {name}"))?;
                tensor(v).map_err(|e| e.to_string())
            })
            .collect()
    }
}

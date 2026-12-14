//! Production StripNet v4 geometry, NV12 sampling, and classification.
use openpilot_msgq::VisionLayout;
use openpilot_opencv_runtime as cv;
use openpilot_ssikssik_services::Result;
use openpilot_ui_core::calibration_math::{multiply, rotation, Matrix};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

pub const ASSETS: &str = "openpilot/selfdrive/ssikssik/lane_type/assets";
const NAME: &str = "lane_strip_v4";
const HASH: &str = "03e5f51537013160cb33d88f6694edda534baf7df49ee7ca563c8686e7d4b2ad";
const TYPE: [&str; 5] = ["dashed", "solid", "dbl_near", "dbl_far", "unknown"];
const COLOR: [&str; 3] = ["white", "yellow", "blue"];
const SIDE: usize = 128;
pub type Line = Vec<[f64; 3]>;
pub struct Frame<'a> {
    pub pixels: &'a [u8],
    pub layout: VisionLayout,
    pub matrix: Matrix,
}
pub fn projection([w, h, f]: [f64; 3], layout: VisionLayout, rpy: [f64; 3]) -> Matrix {
    let (sx, sy) = (layout.width as f64 / w, layout.height as f64 / h);
    multiply(
        [
            [w * sx / 2., f * sx, 0.],
            [h * sy / 2., 0., f * sy],
            [1., 0., 0.],
        ],
        rotation(rpy),
    )
}
fn interpolate(line: &Line, d: f64) -> [f64; 3] {
    let i = line.partition_point(|p| p[0] < d).clamp(1, line.len() - 1);
    let (a, b) = (line[i - 1], line[i]);
    let t = (d - a[0]) / (b[0] - a[0]);
    [d, a[1] + t * (b[1] - a[1]), a[2] + t * (b[2] - a[2])]
}
fn project(m: Matrix, point: [f64; 3], axis: usize) -> Option<f64> {
    let [x, y, z] = m.map(|r| r[0] * point[0] + r[1] * point[1] + r[2] * point[2]);
    let v = if axis == 0 { x / z } else { y / z };
    (z > 0.1 && v.is_finite()).then_some(v)
}
fn rows(m: Matrix, line: &Line, height: usize) -> Option<Vec<(usize, f64, f64)>> {
    if line.len() < 3
        || line[0][0] > 4.5
        || line.last()?[0] < 21.
        || line.iter().flatten().any(|v| !v.is_finite())
        || line.windows(2).any(|p| p[1][0] <= p[0][0])
    {
        return None;
    }
    let distance = |i: usize| 4.5 + i as f64 * ((4.5 + 0.02) - 4.5);
    let v = (0..=775)
        .map(|i| project(m, interpolate(line, distance(i)), 1))
        .collect::<Option<Vec<_>>>()?;
    if v.windows(2).any(|p| p[0] <= p[1]) {
        return None;
    }
    let top = v.last()?.ceil().max(0.) as usize;
    let bottom = (v[0].floor() as usize).min((height as f64 * 0.86) as usize - 1);
    if bottom.saturating_sub(top) < 8 {
        return None;
    }
    (top..=bottom)
        .map(|row| {
            let i = v.partition_point(|&h| h > row as f64).clamp(1, v.len() - 1);
            let t = (row as f64 - v[i]) / (v[i - 1] - v[i]);
            let [x, y, z] = interpolate(line, distance(i) + t * (distance(i - 1) - distance(i)));
            Some((
                row,
                project(m, [x, y - 1., z], 0)?,
                project(m, [x, y + 1., z], 0)?,
            ))
        })
        .collect()
}

impl Frame<'_> {
    pub fn extract(&self, line: &Line, mirror: bool, batch: &mut Vec<f32>) -> Result<bool> {
        let l = self.layout;
        if l.width < 2
            || l.height < 2
            || l.width % 2 != 0
            || l.height % 2 != 0
            || l.stride < l.width
            || l.stride % 2 != 0
            || l.stride
                .checked_mul(l.height)
                .is_none_or(|n| n > l.uv_offset)
            || l.uv_offset > self.pixels.len()
            || l.stride * (l.height / 2) > self.pixels.len() - l.uv_offset
        {
            return Err("invalid NV12 layout".into());
        }
        let Some(geometry) = rows(self.matrix, line, l.height) else {
            return Ok(false);
        };
        let mut mx = Vec::with_capacity(geometry.len() * SIDE * 4);
        let mut my = Vec::with_capacity(geometry.len() * SIDE * 4);
        for &(y, left, right) in &geometry {
            for i in 0..4 * SIDE {
                let t = (i as f64 + 0.5) / (4 * SIDE) as f64;
                mx.push((left + t * (right - left)) as f32);
                my.push(y as f32);
            }
        }
        let remapped = cv::remap_nv12(
            self.pixels,
            cv::Dimensions::new(l.width.try_into()?, l.height.try_into()?)?,
            l.stride,
            l.uv_offset,
            cv::Dimensions::new((4 * SIDE) as u32, geometry.len() as u32)?,
            &mx,
            &my,
        )?;
        let mut packed = Vec::with_capacity(geometry.len() * SIDE * 3);
        // The reference truncates each 4:1 horizontal box mean before vertical resize.
        for group in remapped.chunks_exact(12) {
            for c in 0..3 {
                let sum = (0..4).map(|j| u16::from(group[3 * j + c])).sum::<u16>();
                packed.push((sum / 4) as u8);
            }
        }
        let size = cv::Dimensions::new(SIDE as u32, geometry.len() as u32)?;
        let image = cv::ImageView::new(&packed, cv::ImageLayout::new(size, cv::Format::Rgb)?)?;
        let resize = if geometry.len() > SIDE {
            cv::resize_area
        } else {
            cv::resize_linear
        };
        let data = resize(image, cv::Dimensions::new(SIDE as u32, SIDE as u32)?)?.into_data();
        for c in 0..3 {
            for row in data.chunks_exact(SIDE * 3) {
                for i in 0..SIDE {
                    batch.push(f32::from(
                        row[3 * if mirror { SIDE - 1 - i } else { i } + c],
                    ));
                }
            }
        }
        Ok(true)
    }
}

pub struct Model(cv::DnnNet);
pub struct Prediction {
    pub probabilities: [Option<f64>; 2], // dashed, yellow
    pub reason: &'static str,
    pub extras: Value,
}
impl Prediction {
    pub fn skip(reason: &'static str) -> Self {
        Self {
            probabilities: [None; 2],
            reason,
            extras: json!({}),
        }
    }
    fn decide(t: &[f32], c: &[f32]) -> Result<Self> {
        fn softmax(xs: &[f32]) -> Result<(usize, Vec<f64>)> {
            if xs.iter().any(|v| !v.is_finite()) {
                return Err("nonfinite StripNet logits".into());
            }
            let winner = (1..xs.len()).fold(0, |a, b| if xs[b] > xs[a] { b } else { a });
            let exp = xs
                .iter()
                .map(|&v| (f64::from(v) - f64::from(xs[winner])).exp())
                .collect::<Vec<_>>();
            let sum = exp.iter().sum::<f64>();
            Ok((winner, exp.into_iter().map(|v| v / sum).collect()))
        }
        let (kind, pt) = softmax(t)?;
        let (color, pc) = softmax(c)?;
        let extras = json!({"typeClass":TYPE[kind],"colorClass":COLOR[color],"double":matches!(kind,2|3),"blue":color==2,"pUnknown":pt[4]});
        if kind == 4 {
            return Ok(Self {
                extras,
                ..Self::skip("unknown")
            });
        }
        let dashed = ((pt[0] + pt[2]) / (1. - pt[4])).min(1.);
        Ok(Self {
            probabilities: [Some(dashed), Some(pc[1])],
            reason: "strip_model",
            extras,
        })
    }
}
impl Model {
    pub fn load(root: &Path) -> Result<Self> {
        let path = root.join(ASSETS);
        let model = path.join(format!("{NAME}.onnx"));
        let manifest: Value =
            serde_json::from_slice(&fs::read(path.join(format!("{NAME}.json")))?)?;
        if manifest["version"] != 4
            || manifest["model_sha256"] != HASH
            || format!("{:x}", Sha256::digest(fs::read(&model)?)) != HASH
            || manifest["outputs"] != json!({"type":TYPE,"color":COLOR})
            || manifest["mirror_right"] != true
            || manifest["input"]
                != json!({"name":"strip_ycbcr","shape":[3,SIDE,SIDE],"dtype":"float32"})
            || manifest["strip"] != json!({"half_m":1.0,"cols":SIDE,"rows":SIDE})
            || manifest["threshold"] != 0.9
        {
            return Err("lane_strip_v4 manifest/model mismatch".into());
        }
        cv::initialize(2)?;
        Ok(Self(cv::DnnNet::load(&model)?))
    }
    pub fn info() -> Value {
        json!({"name":NAME,"version":4,"sha256":&HASH[..12],"v4":true})
    }
    pub fn infer(&mut self, batch: &[f32]) -> Result<Vec<Prediction>> {
        if batch.is_empty() {
            return Ok(Vec::new());
        }
        let n = (batch.len() / (3 * SIDE * SIDE)) as i32;
        let shape = [n, 3, 128, 128];
        let input = cv::TensorView::new(&shape, batch);
        let output = self.0.forward(input?, &["type".into(), "color".into()])?;
        let (t, c) = (output[0].view(), output[1].view());
        if t.shape() != [n, 5] || c.shape() != [n, 3] {
            return Err("StripNet output shape mismatch".into());
        }
        t.values()
            .chunks_exact(5)
            .zip(c.values().chunks_exact(3))
            .map(|(t, c)| Prediction::decide(t, c))
            .collect()
    }
}

#[test]
fn python_stripnet_reference() {
    // Deterministic strided NV12. Reference: Extractor.extract + StripModel.infer (OpenCV 4.13).
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut model = Model::load(&root).unwrap();
    let (width, height, stride) = (1344, 760, 1408);
    let uv_offset = stride * height;
    let layout = VisionLayout {
        width,
        height,
        stride,
        uv_offset,
        len: uv_offset * 3 / 2,
    };
    let mut pixels = vec![0; layout.len];
    for (start, h) in [(0, height), (uv_offset, height / 2)] {
        for i in 0..width * h {
            pixels[start + i / width * stride + i % width] = (i * 31 + i / 53) as u8;
        }
    }
    let frame = Frame {
        pixels: &pixels,
        layout,
        matrix: projection([1344., 760., 1141.5], layout, [0.; 3]),
    };
    let mut batch = vec![];
    for (y, expected) in [
        (
            -1.8,
            "a4c802f1a3271381d0b1c308e0c8e5b545429e8600f8a78d231db5aae523ed38",
        ),
        (
            1.8,
            "523b485a14f1fe6c38c6f0cccdbd1ad01422b22469fa75bed356abd4fb51d78a",
        ),
    ] {
        let line = [0., 12., 21., 30.].map(|x| [x, y, 1.4]).to_vec();
        let start = batch.len();
        assert!(frame.extract(&line, y > 0., &mut batch).unwrap());
        let bytes = batch[start..].iter().map(|v| *v as u8).collect::<Vec<_>>();
        assert_eq!(hex::encode(Sha256::digest(bytes)), expected);
    }
    let predictions = model.infer(&batch).unwrap();
    assert_eq!(predictions.len(), 2);
    for (r, expected) in predictions
        .iter()
        .zip([[0.00177309, 0.89756018], [0.00000723, 1.]])
    {
        for (p, v) in r.probabilities.iter().zip(expected) {
            assert!((p.unwrap() - v).abs() < 0.0001);
        }
    }
}

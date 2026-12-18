use super::{native_error, ready, size};
use crate::{bridge::ffi, Dimensions, Error, Format, Image, ImageLayout, ImageView, Rect};
#[derive(Debug)]
pub struct Component {
    pub bounds: [i32; 4],
    pub area: i32,
    pub center: [f64; 2],
}
#[derive(Debug)]
pub struct Components {
    pub labels: Vec<i32>,
    pub stats: Vec<Component>,
}
#[derive(Debug)]
pub struct Contour {
    pub bounds: Rect,
    pub area: f64,
}
fn format(input: ImageView<'_>, expected: Format) -> Result<(), Error> {
    if input.layout().format() != expected {
        return Err(Error::Contract("OpenCV primitive input format mismatch"));
    }
    ready()
}
pub fn rgb_to_gray(input: ImageView<'_>) -> Result<Image, Error> {
    format(input, Format::Rgb)?;
    let dims = input.layout().dimensions();
    let data = ffi::rgb_gray(input.data(), size(dims)).map_err(|e| native_error("RGB2GRAY", e))?;
    Image::from_parts(ImageLayout::new(dims, Format::Gray)?, data)
}
pub fn rgb_to_hsv(input: ImageView<'_>) -> Result<Image, Error> {
    format(input, Format::Rgb)?;
    let dims = input.layout().dimensions();
    let data = ffi::rgb_hsv(input.data(), size(dims)).map_err(|e| native_error("RGB2HSV", e))?;
    Image::from_parts(ImageLayout::new(dims, Format::Hsv)?, data)
}
pub fn connected_components(input: ImageView<'_>) -> Result<Components, Error> {
    format(input, Format::Gray)?;
    let out = ffi::components(input.data(), size(input.layout().dimensions()))
        .map_err(|e| native_error("connectedComponentsWithStats", e))?;
    Ok(Components {
        labels: out.labels,
        stats: out
            .stats
            .into_iter()
            .map(|s| Component {
                bounds: [s.x, s.y, s.width, s.height],
                area: s.area,
                center: [s.center_x, s.center_y],
            })
            .collect(),
    })
}
pub fn morphology_open(input: ImageView<'_>, kernel: Dimensions) -> Result<Image, Error> {
    format(input, Format::Gray)?;
    let dims = input.layout().dimensions();
    let data = ffi::morphology_open(input.data(), size(dims), size(kernel))
        .map_err(|e| native_error("morphologyEx OPEN", e))?;
    Image::from_parts(ImageLayout::new(dims, Format::Gray)?, data)
}
pub fn morphology_close(input: ImageView<'_>, kernel: Dimensions) -> Result<Image, Error> {
    format(input, Format::Gray)?;
    let dims = input.layout().dimensions();
    let data = ffi::morphology_close(input.data(), size(dims), size(kernel))
        .map_err(|e| native_error("morphologyEx CLOSE", e))?;
    Image::from_parts(ImageLayout::new(dims, Format::Gray)?, data)
}
pub fn external_contours(input: ImageView<'_>) -> Result<Vec<Contour>, Error> {
    format(input, Format::Gray)?;
    let out = ffi::external_contours(input.data(), size(input.layout().dimensions()))
        .map_err(|e| native_error("findContours EXTERNAL SIMPLE", e))?;
    out.into_iter()
        .map(|c| {
            Ok(Contour {
                bounds: Rect {
                    x: c.bounds.x,
                    y: c.bounds.y,
                    width: c.bounds.width,
                    height: c.bounds.height,
                },
                area: c.area,
            })
        })
        .collect()
}
pub fn match_template(
    input: ImageView<'_>,
    template: ImageView<'_>,
    mask: Option<ImageView<'_>>,
) -> Result<Vec<f32>, Error> {
    format(input, Format::Gray)?;
    format(template, Format::Gray)?;
    let (dims, patch) = (input.layout().dimensions(), template.layout().dimensions());
    if patch.width() > dims.width() || patch.height() > dims.height() {
        return Err(Error::Contract("template exceeds source"));
    }
    let mask = if let Some(mask) = mask {
        format(mask, Format::Gray)?;
        if mask.layout().dimensions() != patch {
            return Err(Error::Contract("template mask differs from template"));
        }
        mask.data()
    } else {
        &[]
    };
    ffi::match_template(input.data(), size(dims), template.data(), size(patch), mask)
        .map_err(|e| native_error("matchTemplate CCOEFF_NORMED", e))
}

pub fn match_template_ccorr(
    input: ImageView<'_>,
    template: ImageView<'_>,
    mask: Option<ImageView<'_>>,
) -> Result<Vec<f32>, Error> {
    format(input, Format::Gray)?;
    format(template, Format::Gray)?;
    let (dims, patch) = (input.layout().dimensions(), template.layout().dimensions());
    if patch.width() > dims.width() || patch.height() > dims.height() {
        return Err(Error::Contract("template exceeds source"));
    }
    let mask = if let Some(mask) = mask {
        format(mask, Format::Gray)?;
        if mask.layout().dimensions() != patch {
            return Err(Error::Contract("template mask differs from template"));
        }
        mask.data()
    } else {
        &[]
    };
    ffi::match_template_ccorr(input.data(), size(dims), template.data(), size(patch), mask)
        .map_err(|e| native_error("matchTemplate CCORR_NORMED", e))
}

pub fn morphology_tophat(input: ImageView<'_>, kernel: Dimensions) -> Result<Image, Error> {
    format(input, Format::Gray)?;
    let dims = input.layout().dimensions();
    let data = ffi::morphology_tophat(input.data(), size(dims), size(kernel))
        .map_err(|e| native_error("morphologyEx TOPHAT", e))?;
    Image::from_parts(ImageLayout::new(dims, Format::Gray)?, data)
}
pub fn distance_transform(input: ImageView<'_>) -> Result<Vec<f32>, Error> {
    format(input, Format::Gray)?;
    ffi::distance_transform(input.data(), size(input.layout().dimensions()))
        .map_err(|e| native_error("distanceTransform L2 mask5", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn morphology_close_matches_thresholded_open_across_boundaries() {
        match crate::initialize(2) {
            Ok(()) | Err(Error::ThreadCount { .. }) => {}
            Err(error) => panic!("initialize OpenCV failed: {error}"),
        }
        let palette = [0_u8, 44, 45, 69, 70, 99, 100, 129, 130, 255];
        let kernel = Dimensions::new(3, 2).unwrap();
        let mut state = 186_u64;
        for (width, height) in [(125_u32, 54_u32), (69, 40)] {
            let dims = Dimensions::new(width, height).unwrap();
            let layout = ImageLayout::new(dims, Format::Gray).unwrap();
            let gray: Vec<u8> = (0..(width as usize * height as usize))
                .map(|_| {
                    state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                    palette[((state >> 32) as usize) % palette.len()]
                })
                .collect();
            let closed = morphology_close(ImageView::new(&gray, layout).unwrap(), kernel).unwrap();
            for threshold in [45_u8, 70, 100, 130] {
                let from_close: Vec<u8> = closed
                    .view()
                    .data()
                    .iter()
                    .map(|v| if *v < threshold { 255 } else { 0 })
                    .collect();
                let binary: Vec<u8> = gray
                    .iter()
                    .map(|v| if *v < threshold { 255 } else { 0 })
                    .collect();
                let from_open =
                    morphology_open(ImageView::new(&binary, layout).unwrap(), kernel).unwrap();
                assert_ne!(from_close, binary);
                assert_eq!(
                    from_close.as_slice(),
                    from_open.view().data(),
                    "size {width}x{height} threshold {threshold}"
                );
            }
        }
    }
}

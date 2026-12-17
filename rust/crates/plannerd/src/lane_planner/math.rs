// Preserve scalar broadcasting for single-valued lane inputs.
pub(super) fn samples(values: &[f64]) -> Option<[f64; 33]> {
    match values {
        [single] => Some([*single; 33]),
        _ => values.try_into().ok(),
    }
}

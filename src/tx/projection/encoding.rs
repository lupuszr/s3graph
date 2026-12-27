use super::*;

/// Representation of stored document vectors. Query vectors stay in f32.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum VectorEncoding {
    #[default]
    F32,
    Int8,
}

fn floats(row: &[u8]) -> impl Iterator<Item = f32> + Clone {
    row.chunks_exact(4)
        .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
}

// The per-row positive multiplier cancels in cosine. Compute it in f64
// to handle even subnormal f32 inputs without overflow.
fn quantize(values: impl Iterator<Item = f32> + Clone) -> Bytes {
    let max = values.clone().map(f32::abs).fold(0., f32::max);
    let multiplier = 127. / f64::from(max);
    values
        .map(|x| (f64::from(x) * multiplier).round() as i8 as u8)
        .collect()
}

impl VectorEncoding {
    pub(super) fn width(self, dim: usize) -> usize {
        match self {
            Self::F32 => dim * 4,
            Self::Int8 => dim,
        }
    }

    // Both entry points require a previously checked, finite, nonzero row.
    pub(super) fn pack(self, v: &[f32]) -> Bytes {
        match self {
            Self::F32 => v.iter().flat_map(|x| x.to_le_bytes()).collect(),
            Self::Int8 => quantize(v.iter().copied()),
        }
    }

    pub(super) fn from_f32_bytes(row: &[u8]) -> Bytes {
        quantize(floats(row))
    }

    pub(super) fn validate(self, row: &[u8]) -> Result<()> {
        let valid = match self {
            Self::F32 => {
                let norm = floats(row).map(|x| f64::from(x).powi(2)).sum::<f64>();
                norm > 0. && norm.is_finite()
            }
            Self::Int8 => row.iter().map(|&x| (x as i8).unsigned_abs()).max() == Some(127),
        };
        ensure!(valid, "invalid stored vector");
        Ok(())
    }

    pub(super) fn cosine(self, row: &[u8], query: &[f32], qnorm: f64) -> f64 {
        fn score(xs: impl Iterator<Item = f64>, query: &[f32], qnorm: f64) -> f64 {
            let mut dot = 0.;
            let mut norm = 0.;
            for (x, &y) in xs.zip(query) {
                norm += x * x;
                dot += x * f64::from(y);
            }
            (dot / (qnorm * norm.sqrt())).clamp(-1., 1.)
        }
        match self {
            Self::F32 => score(floats(row).map(f64::from), query, qnorm),
            Self::Int8 => score(row.iter().map(|&x| f64::from(x as i8)), query, qnorm),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::VectorEncoding::*;
    #[test]
    fn signed_cosine_and_extremes() {
        for scale in [f32::from_bits(1), 1., f32::MAX] {
            let x = [-scale, 0., scale];
            let bytes = Int8.pack(&x);
            assert_eq!(bytes.as_ref(), &[129, 0, 127]);
            assert_eq!(bytes, super::VectorEncoding::from_f32_bytes(&F32.pack(&x)));
            Int8.validate(&bytes).unwrap();
            assert!(Int8.cosine(&bytes, &[1., 0., -1.], 2f64.sqrt()) < -0.999999);
        }
        for corrupt in [[0, 0], [126, 1], [127, 128]] {
            assert!(Int8.validate(&corrupt).is_err());
        }
    }
}

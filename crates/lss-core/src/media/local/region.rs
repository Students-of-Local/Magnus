use serde::Serialize;
use std::str::FromStr;

/// Normalized rectangle with a top-left origin, validated before spawning ffmpeg.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Region {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl FromStr for Region {
    type Err = &'static str;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        const BAD: &str = "expected x,y,width,height inside [0,1] with positive width and height";
        let mut parts = raw.split(',');
        let mut value = || {
            parts
                .next()
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|v| (0.0..=1.0).contains(v))
                .ok_or(BAD)
        };
        let [x, y, width, height] = [value()?, value()?, value()?, value()?];
        if parts.next().is_some()
            || !(x < x + width && x + width <= 1.0 && y < y + height && y + height <= 1.0)
        {
            return Err(BAD);
        }
        Ok(Self {
            x,
            y,
            width,
            height,
        })
    }
}

impl Region {
    pub(super) fn filter(self) -> String {
        // Interpolate validated numbers only. Clamp subpixel spans to one pixel.
        let Self {
            x,
            y,
            width,
            height,
        } = self;
        format!("crop='max(1,iw*{width})':'max(1,ih*{height})':iw*{x}:ih*{y}:exact=1,")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rectangle_is_nonempty_finite_and_inside_frame() {
        for invalid in [
            "",
            "0,0,1",
            "0,0,1,1,0",
            "-1,0,1,1",
            "0,0,0,1",
            "0,0,1,0",
            "0.6,0,0.5,1",
            "0,0.5,1,0.6",
            "NaN,0,1,1",
            "0,0,inf,1",
            "0,0,1,1;scale=2",
        ] {
            assert!(invalid.parse::<Region>().is_err(), "{invalid}");
        }
        let r: Region = "0.5,0,0.5,1".parse().unwrap();
        assert_eq!(
            serde_json::to_value(r).unwrap(),
            serde_json::json!({"x":0.5,"y":0.0,"width":0.5,"height":1.0})
        );
        assert!("0,0,1,1".parse::<Region>().is_ok());
    }
}

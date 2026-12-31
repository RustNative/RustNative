//! The data layer's host contracts: the device's conditions for constrained
//! work, and image decoding for the image loader.

use rustnative_core::{AppError, ImageData, ServiceError};
use rustnative_data::image::{check_whole, subsample};
use rustnative_data::{Conditions, ImageDecoder, ImageLoader, fitted};

use super::java;
use crate::jni_host::{Arg, Class, Ret};

/// The network (`ConnectivityManager`'s active network has internet) and
/// power (`BatteryManager.isCharging`).
#[derive(Debug, Clone, Copy, Default)]
pub struct AndroidConditions;

impl Conditions for AndroidConditions {
    fn network(&self) -> Result<bool, ServiceError> {
        java(Class::Services, "network", "()Z", &[]).map(Ret::bool)
    }

    fn charging(&self) -> Result<bool, ServiceError> {
        java(Class::Services, "charging", "()Z", &[]).map(Ret::bool)
    }
}

/// `BitmapFactory`: subsampled while decoding, then scaled to fit. The
/// subsampling is chosen from the declared size so the bitmap is within
/// [`ImageLoader::MAX_PIXELS`] before it is allocated (L8-F2). An image that
/// declares more than [`ImageLoader::MAX_WHOLE_PIXELS`] is refused if its codec
/// may have to keep all of it first.
#[derive(Debug, Clone, Copy, Default)]
pub struct BitmapDecoder;

impl ImageDecoder for BitmapDecoder {
    fn dimensions(&self, bytes: &[u8]) -> Option<(u32, u32)> {
        let bounds = java(Class::Services, "bounds", "([B)[I", &[Arg::Bytes(bytes)]).ok()?.ints();
        let [width, height] = bounds.as_slice() else { return None };
        let side = |value: i32| u32::try_from(value).ok().filter(|value| *value > 0);
        Some((side(*width)?, side(*height)?))
    }

    fn decode(&self, bytes: &[u8], fit: Option<(u32, u32)>) -> Result<ImageData, AppError> {
        let (source_width, source_height) =
            self.dimensions(bytes).ok_or("BitmapFactory read no image")?;
        check_whole(bytes, source_width, source_height)?;
        let (width, height) = fitted(source_width, source_height, fit);
        let sample =
            subsample(source_width, source_height, (width, height), ImageLoader::MAX_PIXELS);
        let int = |value: u32| i32::try_from(value).unwrap_or(i32::MAX);
        let decoded = java(
            Class::Services,
            "decode",
            "([BIII)[I",
            &[
                Arg::Bytes(bytes),
                Arg::Int(int(sample)),
                Arg::Int(int(width)),
                Arg::Int(int(height)),
            ],
        )?
        .ints();
        let [width, height, pixels @ ..] = decoded.as_slice() else {
            return Err("BitmapFactory decoded no image".into());
        };
        let mut rgba = Vec::with_capacity(pixels.len() * 4);
        for pixel in pixels {
            // ARGB, unpremultiplied (`Bitmap.getPixels`).
            let [a, r, g, b] = pixel.to_be_bytes();
            rgba.extend_from_slice(&[r, g, b, a]);
        }
        let (width, height) = (
            u32::try_from(*width).map_err(|_| "a negative width")?,
            u32::try_from(*height).map_err(|_| "a negative height")?,
        );
        Ok(ImageData::rgba(width, height, rgba, false)?)
    }
}

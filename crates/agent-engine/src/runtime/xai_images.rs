//! Request-local picture conversion for xAI, which takes JPEG, PNG and WebP
//! of at least 8 pixels per side and 512 pixels in total
//! (<https://docs.x.ai/developers/model-capabilities/images/understanding>).
//! A GIF goes out as a PNG of its first frame and a smaller picture enlarged,
//! each with a note. The history keeps the original.
use super::image_limits::{
    self, block_at, encode, image_slots, Cache, Projection, INVALID, MAX_ALLOC, MAX_PIXELS,
    RESOURCE, UNSENDABLE,
};
use super::attachments::MAX_IMAGE_BYTES;
use crate::SharedMessage;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use image::{io::Reader, GenericImageView, ImageFormat};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    io::Cursor,
    sync::{Arc, Mutex, OnceLock},
};

const MIN_SIDE: u32 = 8;
const MIN_PIXELS: u64 = 512;
const MAX_SIDE: u32 = 8000;

fn large_enough(w: u32, h: u32) -> bool {
    w.min(h) >= MIN_SIDE && u64::from(w) * u64::from(h) >= MIN_PIXELS
}

/// The header says whether a picture must change: a GIF, or too small.
fn must_change(block: &Value) -> bool {
    let source = &block["source"];
    let (Some(mime), Some(data)) = (source["media_type"].as_str(), source["data"].as_str()) else {
        return false;
    };
    if mime == "image/gif" {
        return true;
    }
    STANDARD
        .decode(data)
        .ok()
        .and_then(|bytes| crate::tools::read::image_dimensions(mime, &bytes))
        .is_some_and(|(w, h)| !large_enough(w, h))
}

fn convert(block: &Value, cache: &Mutex<Cache>) -> Result<Arc<Projection>, String> {
    let source = &block["source"];
    let data = source["data"].as_str().ok_or(INVALID)?;
    let mime = source["media_type"].as_str().ok_or(INVALID)?;
    let mut hash = Sha256::new();
    hash.update(b"synaps-xai-image-v1\0");
    hash.update(mime.as_bytes());
    hash.update([0]);
    hash.update(data.as_bytes());
    let key: [u8; 32] = hash.finalize().into();
    if let Some(hit) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return Ok(hit);
    }
    let bytes = STANDARD.decode(data).map_err(|_| INVALID)?;
    let format = match mime {
        "image/png" => ImageFormat::Png,
        "image/jpeg" => ImageFormat::Jpeg,
        "image/gif" => ImageFormat::Gif,
        // No WebP decoder is built in; only a tiny one gets here.
        _ => return Err(INVALID.into()),
    };
    let (w, h) = crate::tools::read::image_dimensions(mime, &bytes).ok_or(INVALID)?;
    if w == 0 || h == 0 || w.max(h) > MAX_SIDE || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err(RESOURCE.into());
    }
    let mut reader = Reader::with_format(Cursor::new(&bytes), format);
    let mut limits = image::io::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_ALLOC);
    reader.limits(limits);
    let mut picture = reader.decode().map_err(|_| INVALID)?;
    let mut note = String::new();
    if format == ImageFormat::Gif {
        note.push_str("[GIF converted for this request: first frame only, sent as PNG.]");
    }
    let (w, h) = picture.dimensions();
    if !large_enough(w, h) {
        let factor = (1..=MAX_SIDE)
            .take_while(|n| w.max(h) * n <= MAX_SIDE)
            .find(|n| large_enough(w * n, h * n))
            .ok_or(RESOURCE)?;
        let (sent_w, sent_h) = (w * factor, h * factor);
        picture = picture.resize_exact(sent_w, sent_h, image::imageops::FilterType::Nearest);
        note.push_str(&format!(
            "[Image enlarged for this request: original {w}x{h} pixels; sent {sent_w}x{sent_h} pixels.]"
        ));
    }
    let value = Arc::new(Projection {
        data: STANDARD.encode(encode(&picture, false, MAX_IMAGE_BYTES)?),
        mime: "image/png",
        note,
    });
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, value.clone());
    Ok(value)
}

fn convert_all(messages: &mut [SharedMessage], cache: &Mutex<Cache>) -> Result<(), String> {
    let new_input = messages
        .len()
        .checked_sub(1)
        .filter(|&m| messages[m]["role"] == "user");
    // Reverse order keeps slot indices valid when a note is inserted.
    for slot in image_slots(messages).into_iter().rev() {
        if !must_change(block_at(messages, slot)) {
            continue;
        }
        let converted = match convert(block_at(messages, slot), cache) {
            Err(error) if slot.inner.is_none() && Some(slot.msg) == new_input => {
                return Err(error)
            }
            converted => converted,
        };
        let content = &mut Arc::make_mut(&mut messages[slot.msg])["content"];
        let (blocks, index) = match slot.inner {
            Some(inner) => (&mut content[slot.block]["content"], inner),
            None => (content, slot.block),
        };
        let blocks = blocks.as_array_mut().ok_or(INVALID)?;
        match converted {
            Ok(converted) => {
                blocks[index]["source"]["data"] = Value::String(converted.data.clone());
                blocks[index]["source"]["media_type"] = Value::String(converted.mime.into());
                blocks.insert(index + 1, json!({"type": "text", "text": converted.note}));
            }
            // A history picture that can't be sent never fails the request.
            Err(_) => blocks[index] = json!({"type": "text", "text": UNSENDABLE}),
        }
    }
    Ok(())
}

/// `messages` with every picture in a form xAI takes; `None` when the history
/// has no picture at all.
pub(super) async fn sendable(
    messages: &[SharedMessage],
) -> Result<Option<Vec<SharedMessage>>, String> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    if image_slots(messages).is_empty() {
        return Ok(None);
    }
    let mut outgoing = messages.to_vec();
    let permit = image_limits::decoder_permit().await?;
    image_limits::blocking_with_permit(permit, move || {
        convert_all(
            &mut outgoing,
            CACHE.get_or_init(|| Mutex::new(Cache::default())),
        )?;
        Ok(Some(outgoing))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(mime: &str, bytes: &[u8]) -> Value {
        json!({"type": "image", "source": {"type": "base64", "media_type": mime,
            "data": STANDARD.encode(bytes)}})
    }

    fn raster(w: u32, h: u32, format: ImageFormat) -> Value {
        let picture = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            w,
            h,
            image::Rgb([200, 20, 20]),
        ));
        let mut out = Cursor::new(Vec::new());
        picture.write_to(&mut out, format).unwrap();
        let mime = match format {
            ImageFormat::Gif => "image/gif",
            ImageFormat::Jpeg => "image/jpeg",
            _ => "image/png",
        };
        block(mime, out.get_ref())
    }

    fn user(blocks: Vec<Value>) -> SharedMessage {
        Arc::new(json!({"role": "user", "content": blocks}))
    }

    fn sent_size(block: &Value) -> (u32, u32) {
        let bytes = STANDARD
            .decode(block["source"]["data"].as_str().unwrap())
            .unwrap();
        crate::tools::read::image_dimensions(block["source"]["media_type"].as_str().unwrap(), &bytes)
            .unwrap()
    }

    #[tokio::test]
    async fn gif_goes_out_as_png_with_a_note_and_the_history_keeps_it() {
        let gif = raster(40, 30, ImageFormat::Gif);
        let history = vec![
            user(vec![gif.clone()]),
            user(vec![
                json!({"type": "tool_result", "tool_use_id": "t", "content": [gif.clone()]}),
            ]),
        ];
        let sent = sendable(&history).await.unwrap().unwrap();
        for blocks in [&sent[0]["content"], &sent[1]["content"][0]["content"]] {
            assert_eq!(blocks[0]["source"]["media_type"], "image/png");
            assert_eq!(sent_size(&blocks[0]), (40, 30));
            assert!(blocks[1]["text"].as_str().unwrap().contains("first frame only"));
        }
        assert_eq!(history[0]["content"][0], gif);
    }

    #[tokio::test]
    async fn small_pictures_are_enlarged_and_others_stay_as_they_are() {
        let fine = raster(32, 16, ImageFormat::Jpeg);
        let history = vec![user(vec![
            raster(4, 4, ImageFormat::Png),
            raster(16, 16, ImageFormat::Png),
            fine.clone(),
        ])];
        let sent = sendable(&history).await.unwrap().unwrap();
        let blocks = sent[0]["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 5);
        assert_eq!(sent_size(&blocks[0]), (24, 24));
        assert!(blocks[1]["text"].as_str().unwrap().contains("original 4x4"));
        assert_eq!(sent_size(&blocks[2]), (32, 32));
        assert_eq!(blocks[4], fine);
    }

    #[tokio::test]
    async fn a_picture_that_cannot_change_is_refused_as_new_input_and_omitted_from_history() {
        // A GIF header without any frame.
        let broken = block("image/gif", b"GIF89a\x10\x00\x20\x00\x00\x00\x00;");
        assert!(sendable(&[user(vec![broken.clone()])]).await.is_err());
        let later = json!({"role": "user", "content": "go on"});
        let sent = sendable(&[user(vec![broken]), Arc::new(later)])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(sent[0]["content"][0]["text"], UNSENDABLE);
    }

    #[tokio::test]
    async fn a_history_without_pictures_is_not_copied() {
        let text = Arc::new(json!({"role": "user", "content": "hello"}));
        assert!(sendable(&[text]).await.unwrap().is_none());
    }
}

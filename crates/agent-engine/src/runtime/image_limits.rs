//! Anthropic-only outgoing image projection. The side rule is independent of
//! image count. Count/byte retirement lives in image_retention: over the
//! originals before projection, and over the projected sizes here, since a
//! resized image can weigh more than its original.
use super::attachments::{serialized_size, MAX_HISTORY_ENCODED_BYTES, MAX_IMAGE_BYTES};
use super::image_retention::{plan_projected, Retention, MAX_ORIGINAL_BYTES, OMITTED};
use crate::SharedMessage;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use image::{io::Reader, GenericImageView, ImageEncoder, ImageFormat};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    io::{Cursor, Write},
    sync::{Arc, Mutex, OnceLock},
};

const MAX_SIDE: u32 = 2000;
pub(super) const MAX_PIXELS: u64 = 16_000_000;
// image 0.24 partial library guard, NOT a total JPEG decoder memory ceiling:
// limits are not propagated to JPEG internals (e.g. progressive buffers).
// The 16 MP cap and one worker bound workload, not decoder memory to 128 MiB.
pub(super) const MAX_ALLOC: u64 = 128 * 1024 * 1024;
const CACHE_BYTES: usize = 16 * 1024 * 1024;
const CACHE_COUNT: usize = 16;
/// Remembered projected sizes (about 60 bytes each).
const SIZE_COUNT: usize = 4096;
pub(super) const INVALID: &str = "Image projection failed: corrupt or unsupported image; export a static PNG/JPEG at most 2000 pixels per side and reattach it";
pub(super) const RESOURCE: &str = "Image projection exceeds resource limits; export a static PNG/JPEG at most 2000 pixels per side and reattach it";
const NEW_INPUT_OVER_BUDGET: &str = "The images in this message exceed the request budget once resized to at most 2000 pixels per side; attach fewer images at a time or export smaller ones";
/// What a history image that cannot be sent leaves in its place.
pub(super) const UNSENDABLE: &str = "[Image omitted: it could not be sent within the image limits. Re-export it as a static PNG or JPEG at most 2000 pixels per side and attach or read it again if it is still needed.]";

/// Where an image block sits: `content[block]` of message `msg`, or
/// `content[block].content[inner]` for media nested in a `tool_result`.
#[derive(Clone, Copy, Debug)]
pub(super) struct Slot {
    pub(super) msg: usize,
    pub(super) block: usize,
    pub(super) inner: Option<usize>,
}

fn is_image(block: &Value) -> bool {
    block["type"] == "image"
}

/// Every image block in send order, oldest first. Mirrors the shapes the
/// attachment preflight admits: top-level `content[]` and one level of
/// `tool_result.content[]`.
pub(super) fn image_slots(messages: &[SharedMessage]) -> Vec<Slot> {
    let mut slots = Vec::new();
    for (msg, message) in messages.iter().enumerate() {
        let Some(blocks) = message["content"].as_array() else {
            continue;
        };
        for (block, b) in blocks.iter().enumerate() {
            if is_image(b) {
                slots.push(Slot {
                    msg,
                    block,
                    inner: None,
                });
            } else if let Some(nested) = b["content"].as_array() {
                for (inner, n) in nested.iter().enumerate() {
                    if is_image(n) {
                        slots.push(Slot {
                            msg,
                            block,
                            inner: Some(inner),
                        });
                    }
                }
            }
        }
    }
    slots
}

pub(super) fn block_at(messages: &[SharedMessage], slot: Slot) -> &Value {
    let outer = &messages[slot.msg]["content"][slot.block];
    match slot.inner {
        Some(inner) => &outer["content"][inner],
        None => outer,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Projection {
    pub(super) data: String,
    pub(super) mime: &'static str,
    pub(super) note: String,
}

/// What a projected image puts on the wire in place of its original's data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Size {
    data: usize,
    mime: usize,
}
impl From<&Projection> for Size {
    fn from(p: &Projection) -> Self {
        Self {
            data: p.data.len(),
            mime: p.mime.len(),
        }
    }
}

#[derive(Default)]
pub(super) struct Cache {
    entries: VecDeque<([u8; 32], Arc<Projection>)>,
    bytes: usize,
    /// Sizes outlive the evicted outputs: an image retired for its projected
    /// size is weighed on every request, and must not be encoded for that.
    sizes: HashMap<[u8; 32], Size>,
}
impl Cache {
    pub(super) fn get(&self, key: &[u8; 32]) -> Option<Arc<Projection>> {
        self.entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    }
    pub(super) fn insert(&mut self, key: [u8; 32], value: Arc<Projection>) {
        if self.sizes.len() >= SIZE_COUNT {
            self.sizes.clear();
        }
        self.sizes.insert(key, Size::from(&*value));
        let size = value.data.len() + value.note.len();
        if size > CACHE_BYTES {
            return;
        }
        while self.entries.len() >= CACHE_COUNT || self.bytes + size > CACHE_BYTES {
            if let Some((_, old)) = self.entries.pop_front() {
                self.bytes -= old.data.len() + old.note.len();
            }
        }
        self.bytes += size;
        self.entries.push_back((key, value));
    }
}

/// A Write-only encoder sink: fail before extending past the raw image budget.
struct BoundedOutput {
    bytes: Vec<u8>,
    limit: usize,
}
impl Write for BoundedOutput {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.len() > self.limit.saturating_sub(self.bytes.len()) {
            return Err(std::io::Error::other(RESOURCE));
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(super) fn encode(image: &image::DynamicImage, jpeg: bool, limit: usize) -> Result<Vec<u8>, String> {
    let mut out = BoundedOutput {
        bytes: Vec::new(),
        limit,
    };
    if jpeg {
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85)
            .encode_image(image)
            .map_err(|_| RESOURCE)?;
    } else {
        // An opaque raster stays RGB: an added alpha channel only adds bytes.
        let (raw, color) = if image.color().has_alpha() {
            (image.to_rgba8().into_raw(), image::ColorType::Rgba8)
        } else {
            (image.to_rgb8().into_raw(), image::ColorType::Rgb8)
        };
        image::codecs::png::PngEncoder::new(&mut out)
            .write_image(&raw, image.width(), image.height(), color)
            .map_err(|_| RESOURCE)?;
    }
    Ok(out.bytes)
}

// Walk PNG chunks (not arbitrary compressed bytes) to reject APNG when resizing.
fn animated_png(bytes: &[u8]) -> bool {
    let mut pos = 8usize;
    while let Some(header) = bytes.get(pos..pos.saturating_add(8)) {
        if &header[4..8] == b"acTL" {
            return true;
        }
        let len = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        let Some(next) = pos.checked_add(12).and_then(|n| n.checked_add(len)) else {
            break;
        };
        pos = next;
    }
    false
}

/// The wire form of one image.
#[derive(Clone, Debug)]
enum Projected {
    /// Within the side limit: sent byte-identical.
    Original,
    /// Resized; the output is at hand.
    Resized(Arc<Projection>),
    /// Resized on an earlier request; the output was evicted.
    Measured(Size),
}

impl Projected {
    /// Serialized size of `block` as it is sent. JSON never escapes base64 or
    /// a media type, so swapping them changes the size by their lengths alone.
    fn wire_size(&self, block: &Value) -> usize {
        // Preflight bounds every original; an unbounded one weighs too much.
        let original = serialized_size(block, MAX_ORIGINAL_BYTES).unwrap_or(MAX_ORIGINAL_BYTES);
        let size = match self {
            Projected::Original => return original,
            Projected::Resized(projection) => Size::from(&**projection),
            Projected::Measured(size) => *size,
        };
        let len = |field: &str| block["source"][field].as_str().map_or(0, str::len);
        (original + size.data + size.mime).saturating_sub(len("data") + len("media_type"))
    }
}

/// [`project`] for its size: an image measured before is not encoded again.
fn measure(block: &Value, cache: &Mutex<Cache>) -> Result<Projected, String> {
    look_up(block, cache, true)
}

fn project(block: &Value, cache: &Mutex<Cache>) -> Result<Option<Arc<Projection>>, String> {
    match look_up(block, cache, false)? {
        Projected::Resized(projection) => Ok(Some(projection)),
        _ => Ok(None),
    }
}

/// `size_is_enough`: answer [`Projected::Measured`] rather than encode again.
fn look_up(block: &Value, cache: &Mutex<Cache>, size_is_enough: bool) -> Result<Projected, String> {
    let source = &block["source"];
    let data = source["data"].as_str().ok_or(INVALID)?;
    let mime = source["media_type"].as_str().ok_or(INVALID)?;
    if source["type"] != "base64" {
        return Err(INVALID.into());
    }
    if data.len() > MAX_IMAGE_BYTES.div_ceil(3) * 4 {
        return Err(RESOURCE.into());
    }
    let mut hash = Sha256::new();
    hash.update(b"synaps-anthropic-image-v2:2000:triangle:jpeg85:rgb-or-rgba-png:jpeg85-fallback:raster-orientation\0");
    hash.update(mime.as_bytes());
    hash.update([0]);
    hash.update(data.as_bytes());
    let key: [u8; 32] = hash.finalize().into();
    {
        let cache = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cache.get(&key) {
            return Ok(Projected::Resized(hit));
        }
        if let Some(size) = cache.sizes.get(&key).filter(|_| size_is_enough) {
            return Ok(Projected::Measured(*size));
        }
    }
    let bytes = STANDARD.decode(data).map_err(|_| INVALID)?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(RESOURCE.into());
    }
    let format = match mime {
        "image/png" => ImageFormat::Png,
        "image/jpeg" => ImageFormat::Jpeg,
        "image/gif" => ImageFormat::Gif,
        "image/webp" => ImageFormat::WebP,
        _ => return Err(INVALID.into()),
    };
    // Cheap bounded header inspection BEFORE constructing any decoder.
    let (w, h) = crate::tools::read::image_dimensions(mime, &bytes).ok_or(INVALID)?;
    if w == 0 || h == 0 || w.max(h) > 8000 {
        return Err(RESOURCE.into());
    }
    // Preserve preexisting structural validation for small originals; do not
    // decode their pixels, even if corrupt data may later be rejected upstream.
    if w.max(h) <= MAX_SIDE {
        return Ok(Projected::Original);
    }
    if u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err(RESOURCE.into());
    }
    // Conservative for GIF/WebP: require a static PNG/JPEG export rather than
    // silently flattening animation. Small originals remain byte-identical.
    if matches!(format, ImageFormat::Gif | ImageFormat::WebP)
        || (format == ImageFormat::Png && animated_png(&bytes))
    {
        return Err("Image projection requires a static PNG/JPEG export for oversized GIF/WebP or animated PNG; reattach an export at most 2000 pixels per side".into());
    }
    let mut reader = Reader::with_format(Cursor::new(&bytes), format);
    let mut limits = image::io::Limits::default();
    limits.max_image_width = Some(8000);
    limits.max_image_height = Some(8000);
    limits.max_alloc = Some(MAX_ALLOC);
    reader.limits(limits);
    let decoded = reader.decode().map_err(|_| INVALID)?;
    if decoded.dimensions() != (w, h) {
        return Err(INVALID.into());
    }
    let longest = u64::from(w.max(h));
    let sent_w = (u64::from(w) * u64::from(MAX_SIDE) / longest).max(1) as u32;
    let sent_h = (u64::from(h) * u64::from(MAX_SIDE) / longest).max(1) as u32;
    let resized = decoded.resize_exact(sent_w, sent_h, image::imageops::FilterType::Triangle);
    let mut jpeg = format == ImageFormat::Jpeg;
    // A PNG that cannot fit the cap as PNG is sent as JPEG q85, same size.
    let encoded = match encode(&resized, jpeg, MAX_IMAGE_BYTES) {
        Err(_) if !jpeg => {
            jpeg = true;
            encode(&resized, true, MAX_IMAGE_BYTES)?
        }
        encoded => encoded?,
    };
    let value = Arc::new(Projection {
        data: STANDARD.encode(encoded),
        mime: if jpeg { "image/jpeg" } else { "image/png" },
        note: format!("[Image resized for this request: original {w}x{h} pixels; sent {sent_w}x{sent_h} pixels. Coordinates refer to sent pixels. Encoded raster orientation is used; EXIF orientation is not applied.]"),
    });
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, value.clone());
    Ok(Projected::Resized(value))
}

/// One image occurrence: its wire form, or the note that replaces it.
type Outcome = Result<Projected, &'static str>;

/// Every image the original replay kept, as it would be sent, and what each
/// occurrence weighs on the wire.
fn measure_kept(
    messages: &[SharedMessage],
    slots: &[Slot],
    retired: usize,
    new_input: impl Fn(Slot) -> bool,
    cache: &Mutex<Cache>,
) -> Result<(Vec<Outcome>, Vec<usize>), String> {
    let mut kept = Vec::with_capacity(slots.len());
    let mut sizes = Vec::with_capacity(slots.len());
    // Outputs are held for sending, but never more than one request can carry:
    // what is sent is always the newest images, so past the budget the oldest
    // output is dropped and only its size stays.
    let (mut held, mut oldest) = (0usize, 0usize);
    for (occurrence, &slot) in slots.iter().enumerate() {
        // A retired image is not projected: its output would be discarded, and
        // its error would fail every request that no longer sends it.
        if occurrence < retired {
            kept.push(Err(OMITTED));
            sizes.push(0);
            continue;
        }
        let block = block_at(messages, slot);
        match measure(block, cache) {
            // New input that cannot be sent is refused, as before.
            Err(error) if new_input(slot) => return Err(error),
            // A history image that cannot be sent never fails the request.
            Err(_) => {
                kept.push(Err(UNSENDABLE));
                sizes.push(0);
            }
            Ok(projected) => {
                sizes.push(projected.wire_size(block));
                if let Projected::Resized(projection) = &projected {
                    held += projection.data.len();
                }
                kept.push(Ok(projected));
            }
        }
        while held > MAX_HISTORY_ENCODED_BYTES {
            if let Ok(Projected::Resized(projection)) = &kept[oldest] {
                let size = Size::from(&**projection);
                held -= size.data;
                kept[oldest] = Ok(Projected::Measured(size));
            }
            oldest += 1;
        }
    }
    Ok((kept, sizes))
}

/// Project the images `original` (the replay over the originals) kept, retire
/// what no longer fits at the projected sizes, and rewrite `messages` as they
/// are sent. Returns the retention that was applied.
fn enforce_with_retirement(
    messages: &mut [SharedMessage],
    original: Retention,
    cache: &Mutex<Cache>,
) -> Result<Retention, String> {
    let slots = image_slots(messages);
    // New input: the top-level images of a newest user message, the person's
    // own attachments. Media in a tool_result is never new input.
    let newest = messages
        .len()
        .checked_sub(1)
        .filter(|&m| messages[m]["role"] == "user");
    let new_input = |slot: Slot| slot.inner.is_none() && Some(slot.msg) == newest;
    let (mut kept, sizes) = measure_kept(messages, &slots, original.retired, new_input, cache)?;
    let retention = plan_projected(messages, original, &sizes)?;
    if retention.retired > original.retired {
        let over = original.retired..retention.retired;
        // The person's own attachments are refused, never dropped silently.
        if slots[over.clone()].iter().any(|&slot| new_input(slot)) {
            return Err(NEW_INPUT_OVER_BUDGET.into());
        }
        tracing::debug!(
            originals = original.retired,
            retired = retention.retired,
            "projected image sizes exceed the request budget: older images retired"
        );
        kept[over].fill(Err(OMITTED));
    }
    // Reverse order keeps original slot indices valid when adding adjacent text.
    for (&slot, kept) in slots.iter().zip(&kept).rev() {
        let projection = match kept {
            Ok(Projected::Original) => continue,
            Ok(Projected::Resized(projection)) => Ok(projection.clone()),
            // Evicted since it was measured: encode it again (deterministic).
            Ok(Projected::Measured(_)) => match project(block_at(messages, slot), cache)? {
                Some(projection) => Ok(projection),
                None => continue,
            },
            Err(note) => Err(*note),
        };
        let message = Arc::make_mut(&mut messages[slot.msg]);
        let (blocks, index) = match slot.inner {
            Some(inner) => (
                message["content"][slot.block]["content"]
                    .as_array_mut()
                    .unwrap(),
                inner,
            ),
            None => (message["content"].as_array_mut().unwrap(), slot.block),
        };
        match projection {
            Ok(projection) => {
                blocks[index]["source"]["data"] = Value::String(projection.data.clone());
                blocks[index]["source"]["media_type"] = Value::String(projection.mime.into());
                blocks.insert(index + 1, json!({"type": "text", "text": projection.note}));
            }
            Err(note) => blocks[index] = json!({"type": "text", "text": note}),
        }
    }
    Ok(retention)
}

/// A query job's projection does not wait for the decoder: with the permit
/// held elsewhere it fails with this, and the query answers `busy`
/// (`session::query`, v3.1 §3).
pub const IMAGE_GATE_BUSY: &str = "image projection is busy";

tokio::task_local! {
    static NONBLOCKING: bool;
}

/// Run `f` as a query job: its image projection takes the decoder's permit
/// without waiting, or fails [`IMAGE_GATE_BUSY`].
pub async fn without_waiting<F: std::future::Future>(f: F) -> F::Output {
    NONBLOCKING.scope(true, f).await
}

fn gate() -> &'static Arc<tokio::sync::Semaphore> {
    static GATE: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
    GATE.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(1)))
}

/// Test seam: hold the process-wide decoder permit.
#[cfg(any(test, feature = "testing"))]
pub async fn hold_gate_for_tests() -> tokio::sync::OwnedSemaphorePermit {
    Arc::clone(gate())
        .acquire_owned()
        .await
        .expect("the gate is never closed")
}

/// The one decoder permit; a query job does not wait for it.
pub(super) async fn decoder_permit() -> Result<tokio::sync::OwnedSemaphorePermit, String> {
    if NONBLOCKING.try_with(|n| *n).unwrap_or(false) {
        Arc::clone(gate())
            .try_acquire_owned()
            .map_err(|_| IMAGE_GATE_BUSY.to_string())
    } else {
        Arc::clone(gate())
            .acquire_owned()
            .await
            .map_err(|_| RESOURCE.to_string())
    }
}

/// Acquire before spawn, then MOVE the permit inside blocking work. Cancellation
/// of the async waiter cannot admit another decoder while this one still runs.
/// Only projected bytes/metadata survive in the process-wide bounded memo cache.
///
/// `original` is the native replay over the originals; the result is what was
/// applied, with the projected sizes counted: it always passes the strict
/// check on the outgoing history.
pub(super) async fn enforce_image_limits(
    messages: &mut [SharedMessage],
    original: Retention,
) -> Result<Retention, String> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    if image_slots(messages).is_empty() {
        return Ok(original);
    }
    let permit = decoder_permit().await?;
    let mut outgoing = messages.to_vec();
    let (outgoing, retention) = blocking_with_permit(permit, move || {
        let retention = enforce_with_retirement(
            &mut outgoing,
            original,
            CACHE.get_or_init(|| Mutex::new(Cache::default())),
        )?;
        Ok::<_, String>((outgoing, retention))
    })
    .await?;
    messages.clone_from_slice(&outgoing);
    Ok(retention)
}

pub(super) async fn blocking_with_permit<T: Send + 'static>(
    permit: tokio::sync::OwnedSemaphorePermit,
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .map_err(|_| "Image projection worker failed; export a smaller static image".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(w: u32, h: u32, jpeg: bool) -> Value {
        let raster = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            w,
            h,
            image::Rgba([60, 120, 180, 128]),
        ));
        json!({"type": "image", "source": {"type": "base64",
            "media_type": if jpeg { "image/jpeg" } else { "image/png" },
            "data": STANDARD.encode(encode(&raster, jpeg, MAX_IMAGE_BYTES).unwrap())}})
    }
    fn history(n: usize, img: &Value) -> Vec<SharedMessage> {
        (0..n)
            .map(|i| {
                Arc::new(json!({"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": format!("t{i}"), "is_error": false,
                     "content": [{"type": "text", "text": "original summary"}, img]}
                ]}))
            })
            .collect()
    }
    fn cache() -> Mutex<Cache> {
        Mutex::new(Cache::default())
    }
    /// A replay over the originals that retired `retired` images.
    fn already(retired: usize) -> Retention {
        Retention {
            retired,
            frontier: None,
        }
    }
    fn enforce(messages: &mut [SharedMessage], cache: &Mutex<Cache>) -> Result<usize, String> {
        enforce_with_retirement(messages, already(0), cache).map(|r| r.retired)
    }
    async fn limit(messages: &mut [SharedMessage], retired: usize) -> Result<usize, String> {
        enforce_image_limits(messages, already(retired))
            .await
            .map(|r| r.retired)
    }
    /// The exact words a history image that cannot be sent leaves.
    const NOTE: &str = "[Image omitted: it could not be sent within the image limits. Re-export it as a static PNG or JPEG at most 2000 pixels per side and attach or read it again if it is still needed.]";
    const MODEL: &str = "anthropic/claude-sonnet-4-6";
    /// Signature, IHDR and IEND only: the attachment preflight admits it, and
    /// projection refuses it (16 MP rule before decoding, or no pixel data).
    fn header_only_png(w: u32, h: u32) -> Value {
        let valid = fixture(2, 2, false);
        let mut bytes = STANDARD
            .decode(valid["source"]["data"].as_str().unwrap())
            .unwrap();
        bytes.truncate(33);
        bytes[16..20].copy_from_slice(&w.to_be_bytes());
        bytes[20..24].copy_from_slice(&h.to_be_bytes());
        bytes.extend_from_slice(b"\x00\x00\x00\x00IEND\xAE\x42\x60\x82");
        json!({"type": "image", "source": {"type": "base64", "media_type": "image/png",
            "data": STANDARD.encode(bytes)}})
    }
    fn text_message(role: &str, text: &str) -> SharedMessage {
        Arc::new(json!({"role": role, "content": [{"type": "text", "text": text}]}))
    }

    #[tokio::test]
    async fn prefix_is_identical_at_1_20_21_22_and_original_arcs_survive() {
        let img = fixture(2001, 4, false);
        let original = history(22, &img);
        let saved = original.clone();
        let mut previous: Vec<SharedMessage> = Vec::new();
        for n in [1, 20, 21, 22] {
            let mut outgoing = original[..n].to_vec();
            assert_eq!(limit(&mut outgoing, 0).await.unwrap(), 0);
            assert_eq!(&outgoing[..previous.len()], previous.as_slice());
            assert_eq!(outgoing[0]["content"][0]["tool_use_id"], "t0");
            assert_eq!(outgoing[0]["content"][0]["is_error"], false);
            assert_eq!(
                outgoing[0]["content"][0]["content"][0]["text"],
                "original summary"
            );
            for (a, b) in original.iter().zip(&saved) {
                assert!(Arc::ptr_eq(a, b));
            }
            assert_eq!(original[0]["content"][0]["content"][1], img);
            previous = outgoing;
        }
    }

    #[test]
    fn boundary_top_level_nested_and_alpha() {
        let c = cache();
        let small = fixture(2000, 2, false);
        let large = fixture(2001, 2, false);
        let mut messages = vec![Arc::new(json!({"role": "user", "content": [small, large,
            {"type": "tool_result", "tool_use_id": "nested", "content": [large]}]}))];
        let original = messages.clone();
        enforce(&mut messages, &c).unwrap();
        assert_eq!(messages[0]["content"][0], original[0]["content"][0]);
        assert_eq!(messages[0]["content"][2]["type"], "text");
        assert_eq!(messages[0]["content"][3]["tool_use_id"], "nested");
        assert_eq!(
            messages[0]["content"][1],
            messages[0]["content"][3]["content"][0]
        );
        let bytes = STANDARD
            .decode(
                messages[0]["content"][1]["source"]["data"]
                    .as_str()
                    .unwrap(),
            )
            .unwrap();
        let raster = image::load_from_memory(&bytes).unwrap();
        assert_eq!(raster.dimensions(), (2000, 1));
        assert_eq!(raster.to_rgba8().get_pixel(0, 0)[3], 128);
        let again = messages.clone();
        enforce(&mut messages, &c).unwrap();
        assert_eq!(messages, again); // no duplicate explanatory text
        let mut unchanged = history(1, &small);
        let saved = unchanged.clone();
        enforce(&mut unchanged, &c).unwrap();
        assert!(Arc::ptr_eq(&saved[0], &unchanged[0]));
    }

    #[test]
    fn jpeg_real_exif_6_8_preserves_encoded_raster() {
        let mut img = fixture(2001, 3, true);
        let baseline = project(&img, &cache()).unwrap().unwrap();
        let bytes = STANDARD
            .decode(img["source"]["data"].as_str().unwrap())
            .unwrap();
        for orientation in [6u8, 8] {
            // Valid Exif/TIFF little-endian IFD0: Orientation SHORT, count 1.
            let mut exif = b"Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
            exif.extend_from_slice(&[orientation, 0, 0, 0, 0, 0, 0, 0]);
            // Also exercise header scanning beyond the old short prefix.
            exif.resize(59_998, 0);
            let mut with_exif = bytes[..2].to_vec();
            with_exif.extend_from_slice(&[0xff, 0xe1]);
            with_exif.extend_from_slice(&60_000u16.to_be_bytes());
            with_exif.extend_from_slice(&exif);
            with_exif.extend_from_slice(&bytes[2..]);
            img["source"]["data"] = STANDARD.encode(with_exif).into();
            let projected = project(&img, &cache()).unwrap().unwrap();
            // Both tags would swap axes if honored. Output must instead be
            // byte-identical to the untagged raster, with metadata stripped.
            assert_eq!(projected, baseline);
            let decoded =
                image::load_from_memory(&STANDARD.decode(&projected.data).unwrap()).unwrap();
            assert_eq!(decoded.dimensions(), (2000, 2));
            assert!(projected.note.contains("EXIF orientation is not applied"));
        }
    }

    #[test]
    fn mixed_multiple_images_and_nested_results_keep_indices() {
        let small = fixture(2, 2, false);
        let wide = fixture(2001, 3, false);
        let tall = fixture(3, 2001, false);
        let text = json!({"type": "text", "text": "keep"});
        let mut messages = vec![Arc::new(json!({"role": "user", "content": [
            wide, text,
            {"type": "tool_result", "tool_use_id": "a", "content": [text, tall, small, wide, text]},
            tall,
            {"type": "tool_result", "tool_use_id": "b", "is_error": false, "content": [wide, text, tall]},
            small, wide
        ]}))];
        let originals = messages.clone();
        let c = cache();
        let projected_block = |img: &Value| {
            let p = project(img, &c).unwrap().unwrap();
            let mut block = img.clone();
            block["source"]["data"] = p.data.clone().into();
            (block, json!({"type": "text", "text": p.note}))
        };
        let (w, wn) = projected_block(&wide);
        let (t, tn) = projected_block(&tall);
        enforce(&mut messages, &c).unwrap();
        assert_eq!(
            *messages[0],
            json!({"role": "user", "content": [
                w, wn, text,
                {"type": "tool_result", "tool_use_id": "a", "content": [text, t, tn, small, w, wn, text]},
                t, tn,
                {"type": "tool_result", "tool_use_id": "b", "is_error": false, "content": [w, wn, text, t, tn]},
                small, w, wn
            ]})
        );
        assert_eq!(originals[0]["content"][0], wide);
    }

    #[test]
    fn cache_hit_eviction_and_byte_count_bounds_are_deterministic() {
        let c = cache();
        let img = fixture(2001, 2, false);
        let first = project(&img, &c).unwrap().unwrap();
        let hit = project(&img, &c).unwrap().unwrap();
        assert!(Arc::ptr_eq(&first, &hit));
        for i in 0..CACHE_COUNT + 1 {
            c.lock().unwrap().insert(
                [i as u8; 32],
                Arc::new(Projection {
                    data: "x".repeat(CACHE_BYTES / 4),
                    mime: "image/png",
                    note: "note".into(),
                }),
            );
        }
        assert!(c.lock().unwrap().entries.len() <= CACHE_COUNT);
        assert!(c.lock().unwrap().bytes <= CACHE_BYTES);
        let miss = project(&img, &c).unwrap().unwrap();
        assert!(!Arc::ptr_eq(&first, &miss));
        assert_eq!(first, miss);
    }

    #[test]
    fn resizing_does_not_independently_evict() {
        let img = fixture(2, 2, false);
        let mut out = history(101, &img);
        assert_eq!(enforce(&mut out, &cache()).unwrap(), 0);
        assert_eq!(out[0]["content"][0]["content"][1], img);
    }

    #[test]
    fn malformed_resource_animation_and_encoder_limits() {
        let mut img = fixture(2001, 2, false);
        img["source"]["data"] = "!!!!".into();
        assert!(project(&img, &cache()).is_err());
        img["source"]["data"] = "A".repeat(MAX_IMAGE_BYTES.div_ceil(3) * 4 + 1).into();
        assert_eq!(project(&img, &cache()).unwrap_err(), RESOURCE);
        // Malformed oversized headers must error, never count-dependent
        // omission: in history every copy is the same note.
        let valid = fixture(2001, 2, false);
        let mut bytes = STANDARD
            .decode(valid["source"]["data"].as_str().unwrap())
            .unwrap();
        bytes.truncate(33);
        img["source"]["data"] = STANDARD.encode(&bytes).into();
        assert_eq!(project(&img, &cache()).unwrap_err(), INVALID);
        for n in [1, 21, 101] {
            let mut messages = history(n, &img);
            assert_eq!(enforce(&mut messages, &cache()), Ok(0));
            assert!(messages
                .iter()
                .all(|m| m["content"][0]["content"][1]["text"] == NOTE));
        }
        bytes[16..20].copy_from_slice(&8000u32.to_be_bytes());
        bytes[20..24].copy_from_slice(&8000u32.to_be_bytes());
        img["source"]["data"] = STANDARD.encode(&bytes).into();
        assert_eq!(project(&img, &cache()).unwrap_err(), RESOURCE);
        let gif = json!({"type": "image", "source": {"type": "base64", "media_type": "image/gif",
            "data": STANDARD.encode(b"GIF89a\xd1\x07\x02\x00\x00\x00\x00")}});
        assert!(project(&gif, &cache())
            .unwrap_err()
            .contains("static PNG/JPEG"));
        assert!(encode(&image::DynamicImage::new_rgba8(2, 2), false, 1).is_err());
        assert!(encode(&image::DynamicImage::new_rgb8(2, 2), true, 1).is_err());
    }

    #[tokio::test]
    async fn unprojectable_history_originals_are_omitted_at_1_and_101() {
        let mut png = fixture(2001, 2, false);
        let mut bytes = STANDARD
            .decode(png["source"]["data"].as_str().unwrap())
            .unwrap();
        bytes.truncate(33);
        bytes.extend_from_slice(b"\x00\x00\x00\x00IEND\xAE\x42\x60\x82");
        png["source"]["data"] = STANDARD.encode(bytes).into();
        let gif = json!({"type":"image", "source":{"type":"base64", "media_type":"image/gif",
            "data":STANDARD.encode(b"GIF89a\xd1\x07\x02\x00\x00\x00\x00\x3b")}});
        let small = fixture(2, 2, false);
        for bad in [gif, png] {
            for n in [1, 101] {
                let mut original = history(1, &bad);
                original.extend(history(n - 1, &small));
                super::super::attachments::validate_history_for_request(
                    "anthropic/claude-sonnet-4-6",
                    &original,
                )
                .unwrap();
                let retired = super::super::image_retention::plan(&original).unwrap();
                assert_eq!(retired, if n == 101 { 40 } else { 0 });
                let mut outgoing = original.clone();
                assert_eq!(limit(&mut outgoing, retired).await, Ok(retired));
                // Retired: OMITTED, never projected. Otherwise the note.
                let note = if n == 101 {
                    super::super::image_retention::OMITTED
                } else {
                    NOTE
                };
                assert_eq!(outgoing[0]["content"][0]["content"][1]["text"], note);
                assert_eq!(original[0]["content"][0]["content"][1], bad);
            }
        }
    }

    #[tokio::test]
    async fn integrated_retirement_discards_projection_but_preserves_originals() {
        let large = fixture(2001, 2, false);
        let original = history(101, &large);
        let mut outgoing = original.clone();
        let retired = super::super::image_retention::plan(&original).unwrap();
        assert_eq!(limit(&mut outgoing, retired).await.unwrap(), 40);
        for message in &outgoing[..40] {
            let content = message["content"][0]["content"].as_array().unwrap();
            assert_eq!(content.len(), 2); // no resize note for retired images
            assert_eq!(content[1]["text"], super::super::image_retention::OMITTED);
        }
        assert_eq!(outgoing[40]["content"][0]["content"][1]["type"], "image");
        assert_eq!(outgoing[40]["content"][0]["content"][2]["type"], "text");
        assert_eq!(original[0]["content"][0]["content"][1], large);
    }

    #[test]
    fn small_corrupt_pixels_retain_structural_only_validation() {
        let mut img = fixture(2, 2, false);
        let mut bytes = STANDARD
            .decode(img["source"]["data"].as_str().unwrap())
            .unwrap();
        // Keep structural header/trailer checks valid, but omit all IDAT pixels.
        bytes.truncate(33);
        bytes.extend_from_slice(b"\x00\x00\x00\x00IEND\xAE\x42\x60\x82");
        assert!(image::load_from_memory(&bytes).is_err());
        img["source"]["data"] = STANDARD.encode(bytes).into();
        let mut messages = history(1, &img);
        let original = messages.clone();
        super::super::attachments::validate_messages("anthropic/claude-sonnet-4-6", &messages)
            .unwrap();
        enforce(&mut messages, &cache()).unwrap();
        assert!(Arc::ptr_eq(&messages[0], &original[0]));
    }

    #[test]
    fn turn_transport_replays_and_validates_before_merging_and_cache_marker() {
        {
            let source = include_str!("api.rs");
            let first = source
                .find("attachments::validate_history_for_request(model, messages)")
                .unwrap();
            let replay = source.find("image_retention::plan_request(").unwrap();
            let sanitize = source
                .find("HelperMethods::sanitize_thinking_blocks(&mut cleaned_messages)")
                .unwrap();
            let wire = source
                .find("HelperMethods::wire_tool_references(&mut cleaned_messages")
                .unwrap();
            let project = source
                .find("image_limits::enforce_image_limits(&mut cleaned_messages, retention)")
                .unwrap();
            let check = source
                .find("attachments::validate_messages(model, &cleaned_messages)")
                .unwrap();
            let marker = source
                .find("HelperMethods::annotate_cache_breakpoint(&mut cleaned_messages")
                .unwrap();
            // The retention anchor is a position in the original messages:
            // after projection (in-place ahead of the frontier), before the
            // merge in thinking sanitation.
            let anchor = source
                .find(
                    "HelperMethods::annotate_retention_anchor(\n            &mut cleaned_messages,",
                )
                .unwrap();
            assert!(first < replay && replay < project && project < check);
            assert!(check < anchor && anchor < sanitize);
            assert!(check < sanitize && sanitize < wire && wire < marker);
        }
    }
    /// A query job (`without_waiting`) never queues on the decoder: with the
    /// permit held it fails busy at once, while a turn's projection waits
    /// for it (v3.1 §3; `CacheExpiry` answers `busy`).
    #[tokio::test]
    async fn a_query_job_s_projection_is_busy_where_a_turn_s_waits() {
        let img = fixture(3000, 20, false);
        let held = hold_gate_for_tests().await;
        let mut outgoing = history(1, &img);
        let r = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            without_waiting(limit(&mut outgoing, 0)),
        )
        .await
        .expect("never waits");
        assert_eq!(r, Err(IMAGE_GATE_BUSY.to_string()));
        let turn = tokio::spawn(async move {
            let mut outgoing = history(1, &img);
            limit(&mut outgoing, 0).await
        });
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(!turn.is_finished(), "a turn waits for the permit");
        drop(held);
        let r = tokio::time::timeout(std::time::Duration::from_secs(30), turn)
            .await
            .unwrap()
            .unwrap();
        assert!(r.is_ok(), "{r:?}");
    }

    #[tokio::test]
    async fn cancelled_waiter_keeps_blocking_permit_until_work_finishes() {
        let gate = Arc::new(tokio::sync::Semaphore::new(1));
        let permit = gate.clone().acquire_owned().await.unwrap();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let waiter = tokio::spawn(blocking_with_permit(permit, move || {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            Ok(())
        }));
        started_rx.await.unwrap();
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        assert!(gate.clone().try_acquire_owned().is_err());
        release_tx.send(()).unwrap();
        let _permit = tokio::time::timeout(std::time::Duration::from_secs(5), gate.acquire_owned())
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn streaming_token_cancel_drops_worker_waiter_but_keeps_permit() {
        let gate = Arc::new(tokio::sync::Semaphore::new(1));
        let permit = gate.clone().acquire_owned().await.unwrap();
        let cancel = tokio_util::sync::CancellationToken::new();
        let token = cancel.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let waiter = tokio::spawn(async move {
            super::super::api::await_or_cancel(
                &token,
                blocking_with_permit(permit, move || {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Ok(())
                }),
            )
            .await
        });
        started_rx.await.unwrap();
        cancel.cancel();
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), waiter).await;
        let held = gate.clone().try_acquire_owned().is_err();
        // Release even if an assertion fails, so the blocking pool can shut down.
        release_tx.send(()).unwrap();
        assert!(matches!(
            result.unwrap().unwrap(),
            Err(crate::RuntimeError::Canceled)
        ));
        assert!(held);
        let _permit = tokio::time::timeout(std::time::Duration::from_secs(5), gate.acquire_owned())
            .await
            .unwrap()
            .unwrap();
    }

    #[test]
    fn projected_output_passes_original_attachment_preflight() {
        let mut messages = history(1, &fixture(2001, 4, false));
        super::super::attachments::validate_messages("anthropic/claude-sonnet-4-6", &messages)
            .unwrap();
        enforce(&mut messages, &cache()).unwrap();
        super::super::attachments::validate_messages("anthropic/claude-sonnet-4-6", &messages)
            .unwrap();
    }

    #[tokio::test]
    async fn unprojectable_history_image_is_omitted_and_the_request_succeeds() {
        let resource = header_only_png(4001, 4001);
        assert_eq!(project(&resource, &cache()).unwrap_err(), RESOURCE);
        let gif = json!({"type":"image", "source":{"type":"base64", "media_type":"image/gif",
            "data":STANDARD.encode(b"GIF89a\xd1\x07\x02\x00\x00\x00\x00\x3b")}});
        for bad in [resource, header_only_png(2001, 2), gif] {
            // An old message the person sent, then an old read-tool result.
            let mut original = vec![Arc::new(json!({"role": "user", "content": [
                {"type": "text", "text": "old"}, bad.clone()]}))];
            original.push(text_message("assistant", "seen"));
            original.extend(history(1, &bad));
            original.push(text_message("assistant", "read"));
            original.push(text_message("user", "next"));
            super::super::attachments::validate_history_for_request(MODEL, &original).unwrap();
            let retired = super::super::image_retention::plan(&original).unwrap();
            assert_eq!(retired, 0);
            let mut outgoing = original.clone();
            assert_eq!(limit(&mut outgoing, retired).await, Ok(0));
            let note = json!({"type": "text", "text": NOTE});
            assert_eq!(outgoing[0]["content"][1], note);
            assert_eq!(outgoing[2]["content"][0]["content"][1], note);
            assert_eq!(
                outgoing[2]["content"][0]["content"][0]["text"],
                "original summary"
            );
            super::super::attachments::validate_messages(MODEL, &outgoing).unwrap();
            assert_eq!(original[2]["content"][0]["content"][1], bad);
        }
    }

    #[tokio::test]
    async fn new_user_attachment_is_refused_but_a_new_tool_result_is_not() {
        let bad = header_only_png(4001, 4001);
        // The person's own new message keeps today's refusal and text, even
        // with an older copy in the history; nothing partial is published.
        let mut original = history(1, &bad);
        original.push(text_message("assistant", "read"));
        original.push(Arc::new(json!({"role": "user", "content": [
            {"type": "text", "text": "look"}, bad.clone()]})));
        super::super::attachments::validate_history_for_request(MODEL, &original).unwrap();
        let mut outgoing = original.clone();
        assert_eq!(limit(&mut outgoing, 0).await, Err(RESOURCE.to_string()));
        assert_eq!(outgoing, original);
        // A tool result is never new input, even as the newest message.
        let mut outgoing = vec![text_message("user", "read it")];
        outgoing.extend(history(1, &bad));
        assert_eq!(limit(&mut outgoing, 0).await, Ok(0));
        assert_eq!(outgoing[1]["content"][0]["content"][1]["text"], NOTE);
    }

    #[test]
    fn retired_images_are_omitted_without_projection() {
        let mut original = history(1, &header_only_png(4001, 4001));
        original.extend(history(1, &fixture(2001, 2, false)));
        original.extend(history(99, &fixture(2, 2, false)));
        let retired = super::super::image_retention::plan(&original).unwrap();
        assert_eq!(retired, 40);
        let c = cache();
        let mut outgoing = original.clone();
        assert_eq!(
            enforce_with_retirement(&mut outgoing, already(retired), &c),
            Ok(already(40))
        );
        for message in &outgoing[..2] {
            assert_eq!(
                message["content"][0]["content"][1]["text"],
                super::super::image_retention::OMITTED
            );
        }
        // Projecting the retired 2001x2 image would have cached its output.
        assert!(c.lock().unwrap().entries.is_empty());
    }

    /// A 2048x2048 opaque RGB PNG, a large read-tool shape. Its rows repeat
    /// every 4, which deflate matches, so the source is small; after the
    /// 2000 px resize no nearby rows match, and as RGBA it exceeds the cap.
    fn opaque_2048_png() -> Value {
        repeated_rows_png(2048, 3)
    }

    /// 2048 px wide, every 4 rows repeated, `bits` of noise per sample.
    fn repeated_rows_png(height: u32, bits: u32) -> Value {
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let base = if bits < 8 { 96 } else { 0 };
        let rows: Vec<u8> = (0..4 * 2048 * 3)
            .map(|_| {
                seed = seed
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                base + (seed >> (64 - bits)) as u8
            })
            .collect();
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new_with_quality(
            &mut png,
            image::codecs::png::CompressionType::Default,
            image::codecs::png::FilterType::Adaptive,
        )
        .write_image(
            &rows.repeat(height as usize / 4),
            2048,
            height,
            image::ColorType::Rgb8,
        )
        .unwrap();
        assert!(png.len() < MAX_IMAGE_BYTES);
        json!({"type": "image", "source": {"type": "base64", "media_type": "image/png",
            "data": STANDARD.encode(png)}})
    }

    #[test]
    fn opaque_2048_png_resizes_and_fits() {
        let c = cache();
        let img = opaque_2048_png();
        let projected = project(&img, &c).unwrap().unwrap();
        let bytes = STANDARD.decode(&projected.data).unwrap();
        assert!(bytes.len() <= MAX_IMAGE_BYTES);
        assert_eq!(
            crate::tools::read::sniff_image_mime(&bytes),
            Some(projected.mime)
        );
        let decoded = image::load_from_memory(&bytes).unwrap();
        assert_eq!(decoded.dimensions(), (2000, 2000));
        // In an old tool result it is sent resized (a cache hit), not omitted.
        let mut messages = history(1, &img);
        messages.push(text_message("user", "next"));
        assert_eq!(enforce(&mut messages, &c), Ok(0));
        let sent = &messages[0]["content"][0]["content"];
        assert_eq!(sent[1]["source"]["media_type"], projected.mime);
        assert_eq!(sent[2]["text"], projected.note.as_str());
        super::super::attachments::validate_messages(MODEL, &messages).unwrap();
        // An opaque raster is a PNG without an added alpha channel.
        let rgb = encode(&image::DynamicImage::new_rgb8(2, 2), false, MAX_IMAGE_BYTES).unwrap();
        let rgb = image::load_from_memory(&rgb).unwrap();
        assert_eq!(rgb.color(), image::ColorType::Rgb8);
    }

    // ─── Projected sizes over the request budget ─────────────────────────

    /// About 100 kB, and megabytes once resized: 2000x585 RGB is noise that
    /// deflate cannot shrink, and always fits the per-image cap as PNG.
    fn grows_when_resized() -> Value {
        repeated_rows_png(600, 8)
    }
    /// The originals' replay, as the transport runs it before projection.
    fn native(messages: &[SharedMessage]) -> Retention {
        use super::super::image_retention::{plan_request, Budget};
        plan_request(messages, Budget::Native).unwrap()
    }
    /// Projection as the transport runs it, strict wire check included.
    fn send(
        messages: &[SharedMessage],
        cache: &Mutex<Cache>,
    ) -> Result<(Vec<SharedMessage>, Retention), String> {
        super::super::attachments::validate_history_for_request(MODEL, messages)?;
        let mut outgoing = messages.to_vec();
        let retention = enforce_with_retirement(&mut outgoing, native(messages), cache)?;
        super::super::attachments::validate_messages(MODEL, &outgoing)?;
        Ok((outgoing, retention))
    }
    /// A tool loop: each round reads one image. Image `i` is in message `2 + 2i`.
    fn read_loop(images: &[Value]) -> Vec<SharedMessage> {
        let mut messages = vec![text_message("user", "go")];
        for (i, img) in images.iter().enumerate() {
            messages.push(Arc::new(json!({"role": "assistant", "content": [
                {"type": "tool_use", "id": format!("t{i}"), "name": "read", "input": {}}]})));
            messages.push(Arc::new(json!({"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": format!("t{i}"), "content": [img]}]})));
        }
        messages
    }
    fn sent_images(messages: &[SharedMessage]) -> usize {
        image_slots(messages).len()
    }

    #[test]
    fn wire_size_is_exactly_what_the_strict_check_counts() {
        let c = cache();
        for img in [
            grows_when_resized(),
            fixture(2001, 40, false),
            fixture(2001, 40, true),
            fixture(20, 20, false),
        ] {
            let mut messages = history(1, &img);
            let measured = measure(&img, &c).unwrap();
            assert_eq!(enforce(&mut messages, &c), Ok(0));
            let sent = &messages[0]["content"][0]["content"][1];
            assert_eq!(
                measured.wire_size(&img),
                serde_json::to_string(sent).unwrap().len()
            );
            // The same from the size alone, once the output is evicted.
            c.lock().unwrap().entries.clear();
            let again = measure(&img, &c).unwrap();
            assert_eq!(again.wire_size(&img), measured.wire_size(&img));
        }
    }

    /// 2026-12-26: 14 screenshots, 20.6 MB of originals (under the 20 MiB
    /// budget), two of them wider than 2000 px. Resized, they weighed more, the
    /// strict check failed the request, and so every later one.
    #[test]
    fn resized_images_over_the_budget_retire_older_ones_in_chunks() {
        let c = cache();
        let img = grows_when_resized();
        let original = serialized_size(&img, usize::MAX).unwrap();
        let projected = measure(&img, &c).unwrap().wire_size(&img);
        assert!(projected > 4 * original, "{original} -> {projected}");
        let fit = MAX_HISTORY_ENCODED_BYTES / projected;
        let rounds = 3 * fit + 2;
        assert!(rounds * original < MAX_HISTORY_ENCODED_BYTES);
        let full = read_loop(&vec![img; rounds]);
        let (mut previous, mut last): (Vec<SharedMessage>, usize) = (Vec::new(), 0);
        let mut retirements = 0;
        for round in 1..=rounds {
            let messages = &full[..1 + 2 * round];
            // By their originals, nothing would ever be retired.
            assert_eq!(native(messages).retired, 0);
            let (outgoing, retention) = send(messages, &c).unwrap();
            assert_eq!(sent_images(&outgoing), round - retention.retired);
            assert!(retention.retired >= last, "monotonic");
            assert!(retention.retired < round, "the newest image is always sent");
            // Ahead of the oldest image the previous request sent, nothing
            // changed: that is where the transport puts its cache anchor.
            let frontier = retention.frontier.unwrap();
            assert_eq!(frontier, (2 + 2 * last, 0));
            let unchanged = frontier.0.min(previous.len());
            assert!(outgoing[..unchanged] == previous[..unchanged]);
            if retention.retired == last {
                // No retirement: the previous request is a prefix of this one.
                assert!(outgoing[..previous.len()] == previous[..]);
            } else {
                retirements += 1;
                assert_eq!(
                    outgoing[2]["content"][0]["content"][0]["text"],
                    super::super::image_retention::OMITTED
                );
            }
            (previous, last) = (outgoing, retention.retired);
        }
        // One retirement per full budget, not one per new image.
        assert_eq!(retirements, 3);
        // Durable history keeps every original.
        assert_eq!(sent_images(&full), rounds);
    }

    #[test]
    fn an_oversized_batch_of_tool_images_is_trimmed_not_failed() {
        let c = cache();
        let img = grows_when_resized();
        let fit = MAX_HISTORY_ENCODED_BYTES / measure(&img, &c).unwrap().wire_size(&img);
        assert!(fit < 8);
        let results = (0..8).map(
            |i| json!({"type": "tool_result", "tool_use_id": format!("t{i}"), "content": [img]}),
        );
        let messages = vec![Arc::new(
            json!({"role": "user", "content": results.collect::<Vec<_>>()}),
        )];
        let (outgoing, retention) = send(&messages, &c).unwrap();
        assert_eq!(retention.retired, 8 - fit);
        assert_eq!(sent_images(&outgoing), fit);
        let results = outgoing[0]["content"].as_array().unwrap();
        for (i, result) in results.iter().enumerate() {
            assert_eq!(result["tool_use_id"], format!("t{i}"));
            assert_eq!(result["content"][0]["type"] == "text", i < 8 - fit);
        }
    }

    #[test]
    fn a_refused_attachment_batch_does_not_fail_the_next_message() {
        let c = cache();
        let img = grows_when_resized();
        let mut messages = vec![Arc::new(json!({"role": "user", "content": vec![img; 8]}))];
        // The person's own attachments are refused, not dropped behind a note.
        let refused = send(&messages, &c).map(|(_, retention)| retention);
        assert_eq!(refused, Err(NEW_INPUT_OVER_BUDGET.to_string()));
        // Still in the history when they write again: that must go through.
        messages.push(text_message("user", "yo"));
        let (outgoing, retention) = send(&messages, &c).unwrap();
        assert!(retention.retired > 0 && retention.retired < 8);
        assert_eq!(sent_images(&outgoing), 8 - retention.retired);
    }

    #[test]
    fn images_retired_by_their_projected_size_are_not_encoded_again() {
        let c = cache();
        let large = grows_when_resized();
        let fit = MAX_HISTORY_ENCODED_BYTES / measure(&large, &c).unwrap().wire_size(&large);
        // The oldest image is one of a kind, and retired by the large ones.
        let mut images = vec![fixture(2001, 2, false)];
        images.extend(vec![large; fit + 1]);
        let messages = read_loop(&images);
        let (first, retention) = send(&messages, &c).unwrap();
        assert!(retention.retired >= 1);
        c.lock().unwrap().entries.clear();
        let (again, _) = send(&messages, &c).unwrap();
        assert!(first == again);
        // Only the large image was needed, so only it was encoded.
        assert_eq!(c.lock().unwrap().entries.len(), 1);
        assert_eq!(c.lock().unwrap().sizes.len(), 2);
    }

    #[test]
    fn remembered_sizes_are_bounded() {
        let mut c = Cache::default();
        let value = project(&fixture(2001, 2, false), &cache())
            .unwrap()
            .unwrap();
        for i in 0..SIZE_COUNT + 1 {
            let mut key = [0; 32];
            key[..8].copy_from_slice(&i.to_le_bytes());
            c.insert(key, value.clone());
            assert!(c.sizes.len() <= SIZE_COUNT);
        }
        assert_eq!(c.entries.len(), CACHE_COUNT);
    }
}

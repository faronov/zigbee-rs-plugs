//! The OTA file.
//!
//! The stock client compares one CRC over the whole payload and never reads the
//! length inside an image. The bootloader reads only that length. So a payload
//! can carry more than the image that is installed first: here a stock image,
//! for the way back.

use std::ops::Range;

use zigbee_plug_core::crc32;

pub const MANUFACTURER: u16 = 0x1141;
pub const IMAGE_TYPE: u16 = 0xD3A3;
/// The stock client refuses a larger file.
pub const MAX_FILE: usize = 0x6_8000;
/// Offset of the stock image in the payload. It ends just below the stock
/// network records when the payload is staged at `0x70000`.
pub const RETURN_OFFSET: usize = 0x1_C000;

const MAGIC: u32 = 0x0BEE_F11E;
const HEADER: usize = 56;
const ELEMENT: usize = 6;
pub const OVERHEAD: usize = HEADER + ELEMENT;
const CRC: usize = 4;

/// Bytes 6 and 7 of an image: "the last four bytes are a CRC".
const CRC_MARK: [u8; 2] = [0x5D, 0x02];
const START_MARK: &[u8; 4] = b"KNLT";
const LENGTH: Range<usize> = 0x18..0x1C;

type Result<T> = core::result::Result<T, String>;

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// Tuya's CRC-32: the usual one without the final inversion.
pub fn tuya_crc(bytes: &[u8]) -> u32 {
    !crc32(bytes)
}

/// What the first file for a real plug consists of. Anything else is a mistake:
/// another loader is untested, and another stock image is not what the loader
/// compares its copy with.
pub const FIRST_VERSION: u32 = 0x4F;
const LOADER: Known = Known {
    length: LOADER_LENGTH,
    crc: LOADER_CRC,
};
/// Stock 1.0.14, without its CRC at the end.
const STOCK: Known = Known {
    length: 309_892 - CRC,
    crc: 0x1F9B_AD74,
};
/// `firmware/tuya-return`, as rehearsed on a module, with the CRC mark.
const LOADER_LENGTH: usize = 5_700;
const LOADER_CRC: u32 = 0x3640_7048;

struct Known {
    length: usize,
    crc: u32,
}

impl Known {
    fn is(&self, bytes: &[u8]) -> bool {
        bytes.len() == self.length && crc32(bytes) == self.crc
    }
}

/// The loader is the one that was rehearsed.
pub fn check_loader(loader: &[u8]) -> Result<()> {
    let mut marked = loader.to_vec();
    if let Some(mark) = marked.get_mut(6..8) {
        mark.copy_from_slice(&CRC_MARK);
    }
    if LOADER.is(&marked) {
        Ok(())
    } else {
        Err(format!(
            "not the rehearsed loader: {} B, CRC {:#010x}",
            marked.len(),
            crc32(&marked)
        ))
    }
}

/// Everything about the first file, on top of [`parse`].
pub fn check_first(file: &[u8]) -> Result<()> {
    let parsed = parse(file)?;
    let payload = parsed.payload;
    if parsed.version != FIRST_VERSION {
        return Err(format!(
            "version {:#x}, not {FIRST_VERSION:#x}",
            parsed.version
        ));
    }
    if payload.len() != RETURN_OFFSET + STOCK.length + 2 * CRC {
        return Err("not the length of the first file".into());
    }
    check_loader(&payload[..parsed.first_image])?;
    if payload[parsed.first_image..RETURN_OFFSET]
        .iter()
        .any(|byte| *byte != 0xFF)
    {
        return Err("something between the loader and the stock image".into());
    }
    let stock = &payload[RETURN_OFFSET..][..STOCK.length + CRC];
    check_stock_image(stock)?;
    if !STOCK.is(&stock[..STOCK.length]) {
        return Err("the stock image is not 1.0.14".into());
    }
    Ok(())
}

/// The length a TLSR8258 image states about itself, if it is one.
pub fn image_length(image: &[u8]) -> Result<usize> {
    if image.len() < 0x20 || &image[8..12] != START_MARK {
        return Err("not a TLSR8258 image: no start mark".into());
    }
    let length = u32_at(image, LENGTH.start) as usize;
    if length < 0x20 || length > image.len() {
        return Err(format!("image states {length} B, has {}", image.len()));
    }
    Ok(length)
}

/// A stock image as Tuya ships it: whole, with a valid CRC.
pub fn check_stock_image(image: &[u8]) -> Result<()> {
    if image_length(image)? != image.len() || image[6..8] != CRC_MARK {
        return Err("not a whole stock image".into());
    }
    let (body, crc) = image.split_at(image.len() - CRC);
    if tuya_crc(body) != u32_at(crc, 0) {
        return Err("stock image: wrong CRC".into());
    }
    Ok(())
}

/// An OTA file with `loader`, which the bootloader installs, and `stock` at
/// [`RETURN_OFFSET`] behind it.
///
/// `running` is the version the plug reports now. Its client only takes a file
/// with another one.
pub fn pack(loader: &[u8], stock: &[u8], version: u32, running: u32) -> Result<Vec<u8>> {
    if version == running {
        return Err(format!("the plug refuses its own version {version:#x}"));
    }
    check_stock_image(stock)?;
    let length = image_length(loader)?;
    if length != loader.len() {
        return Err("loader: stated length differs from the file".into());
    }
    if length > RETURN_OFFSET {
        return Err(format!("loader has {length} B, at most {RETURN_OFFSET}"));
    }

    let mut payload = loader.to_vec();
    payload[6..8].copy_from_slice(&CRC_MARK);
    payload.resize(RETURN_OFFSET, 0xFF);
    payload.extend_from_slice(stock);
    payload.extend_from_slice(&tuya_crc(&payload).to_le_bytes());

    let total = OVERHEAD + payload.len();
    if total > MAX_FILE {
        return Err(format!("file has {total} B, at most {MAX_FILE}"));
    }
    let mut file = Vec::with_capacity(total);
    file.extend_from_slice(&MAGIC.to_le_bytes());
    for value in [0x0100, HEADER as u16, 0, MANUFACTURER, IMAGE_TYPE] {
        file.extend_from_slice(&value.to_le_bytes());
    }
    file.extend_from_slice(&version.to_le_bytes());
    file.extend_from_slice(&2u16.to_le_bytes());
    let mut name = [0; 32];
    name[..18].copy_from_slice(b"zigbee-rs + return");
    file.extend_from_slice(&name);
    file.extend_from_slice(&(total as u32).to_le_bytes());
    file.extend_from_slice(&0u16.to_le_bytes());
    file.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    file.extend_from_slice(&payload);
    Ok(file)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parsed<'a> {
    pub version: u32,
    pub payload: &'a [u8],
    /// Length of the image that the bootloader installs.
    pub first_image: usize,
}

/// Check everything in `file` that the stock client checks, and that the
/// bootloader needs.
pub fn parse(file: &[u8]) -> Result<Parsed<'_>> {
    let fail = |what: &str| Err(what.to_string());
    if file.len() > MAX_FILE {
        return fail("larger than the stock client accepts");
    }
    if file.len() < OVERHEAD + 0x20 || u32_at(file, 0) != MAGIC {
        return fail("not an OTA file");
    }
    if u16_at(file, 6) as usize != HEADER || u16_at(file, 8) != 0 {
        return fail("unexpected header");
    }
    if (u16_at(file, 10), u16_at(file, 12)) != (MANUFACTURER, IMAGE_TYPE) {
        return fail("not for this plug");
    }
    if u32_at(file, 52) as usize != file.len() {
        return fail("wrong total length");
    }
    let payload = &file[OVERHEAD..];
    if u16_at(file, HEADER) != 0 || u32_at(file, HEADER + 2) as usize != payload.len() {
        return fail("not one single image element");
    }
    if payload[6..8] != CRC_MARK {
        return fail("no CRC mark, stock 1.0.14 refuses that");
    }
    let (body, crc) = payload.split_at(payload.len() - CRC);
    if tuya_crc(body) != u32_at(crc, 0) {
        return fail("wrong CRC");
    }
    Ok(Parsed {
        version: u32_at(file, 14),
        payload,
        first_image: image_length(payload)?,
    })
}

fn seal(image: &mut [u8]) {
    image[6..8].copy_from_slice(&CRC_MARK);
    let (body, crc) = image.split_at_mut(image.len() - CRC);
    crc.copy_from_slice(&tuya_crc(body).to_le_bytes());
}

/// Something that looks like an image, for tests and simulations.
pub fn dummy_image(length: usize, seed: u32) -> Vec<u8> {
    let mut random = seed | 1;
    let mut image: Vec<u8> = (0..length)
        .map(|_| {
            random ^= random << 13;
            random ^= random >> 17;
            random ^= random << 5;
            random as u8
        })
        .collect();
    image[8..12].copy_from_slice(START_MARK);
    image[LENGTH].copy_from_slice(&(length as u32).to_le_bytes());
    image
}

/// [`dummy_image`] with the CRC of a stock image.
pub fn dummy_stock_image(length: usize, seed: u32) -> Vec<u8> {
    let mut image = dummy_image(length, seed);
    seal(&mut image);
    image
}

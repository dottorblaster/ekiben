use std::io::{Read, Seek, SeekFrom, Write};

use anyhow::{Context as _, Result, bail};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

pub const MAGIC: [u8; 8] = *b"EKIBNDL\0";
pub const FORMAT_VERSION: u32 = 1;
pub const SHA256_SIZE: usize = 32;
pub const FOOTER_SIZE: usize = 156;

const VERSION_OFFSET: usize = 8;
const EXECUTABLE_OFFSET: usize = 12;
const IMAGE_OFFSET: usize = 60;
const MANIFEST_OFFSET: usize = 108;
const SECTION_SIZE: usize = 48;
const BUFFER_SIZE: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BundleSection {
    pub offset: u64,
    pub length: u64,
    pub sha256: [u8; SHA256_SIZE],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BundleInfo {
    pub executable: BundleSection,
    pub image: BundleSection,
    pub manifest: BundleSection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Executable,
    Image,
    Manifest,
    Complete,
}

#[derive(Debug)]
pub struct BundleWriter<W> {
    inner: W,
    stage: Stage,
    offset: u64,
    executable: Option<BundleSection>,
    image: Option<BundleSection>,
    manifest: Option<BundleSection>,
}

impl<W: Write> BundleWriter<W> {
    pub fn new(inner: W) -> Self {
        Self {
            inner,
            stage: Stage::Executable,
            offset: 0,
            executable: None,
            image: None,
            manifest: None,
        }
    }

    pub fn write_executable<R: Read>(&mut self, reader: R) -> Result<()> {
        if self.stage != Stage::Executable {
            bail!("executable section must be written first");
        }
        self.executable = Some(self.write_section(reader, "executable")?);
        self.stage = Stage::Image;
        Ok(())
    }

    pub fn write_image<R: Read>(&mut self, reader: R) -> Result<()> {
        if self.stage != Stage::Image {
            bail!("image section must be written after the executable section");
        }
        self.image = Some(self.write_section(reader, "image")?);
        self.stage = Stage::Manifest;
        Ok(())
    }

    pub fn write_manifest(&mut self, manifest: &[u8]) -> Result<()> {
        if self.stage != Stage::Manifest {
            bail!("manifest section must be written after the image section");
        }
        if manifest.is_empty() {
            bail!("manifest section must not be empty");
        }
        serde_json::from_slice::<Value>(manifest).context("manifest is not valid JSON")?;
        self.manifest = Some(self.write_section(manifest, "manifest")?);
        self.stage = Stage::Complete;
        Ok(())
    }

    pub fn finish(mut self) -> Result<W> {
        if self.stage != Stage::Complete {
            bail!("bundle is missing one or more sections");
        }
        let info = BundleInfo {
            executable: self.executable.context("executable section is missing")?,
            image: self.image.context("image section is missing")?,
            manifest: self.manifest.context("manifest section is missing")?,
        };
        let footer = encode_footer(&info);
        self.inner
            .write_all(&footer)
            .context("failed to write bundle footer")?;
        self.inner.flush().context("failed to flush bundle")?;
        Ok(self.inner)
    }

    fn write_section<R: Read>(&mut self, mut source: R, name: &str) -> Result<BundleSection> {
        let offset = self.offset;
        let mut length = 0u64;
        let mut hasher = Sha256::new();
        let mut buffer = [0u8; BUFFER_SIZE];

        loop {
            let read = source
                .read(&mut buffer)
                .with_context(|| format!("failed to read {name} section data"))?;
            if read == 0 {
                break;
            }
            let chunk_length = u64::try_from(read).context("section read length exceeds u64")?;
            let next_offset = self
                .offset
                .checked_add(chunk_length)
                .context("bundle offset overflow")?;
            let next_length = length
                .checked_add(chunk_length)
                .context("section length overflow")?;
            self.inner
                .write_all(&buffer[..read])
                .with_context(|| format!("failed to write {name} section"))?;
            hasher.update(&buffer[..read]);
            self.offset = next_offset;
            length = next_length;
        }

        if length == 0 {
            bail!("{name} section must not be empty");
        }

        let sha256 = hasher.finalize().into();
        Ok(BundleSection {
            offset,
            length,
            sha256,
        })
    }
}

#[derive(Debug)]
pub struct BundleReader<R> {
    inner: R,
    info: BundleInfo,
    manifest: Value,
}

impl<R: Read + Seek> BundleReader<R> {
    pub fn open(mut inner: R) -> Result<Self> {
        let file_length = inner
            .seek(SeekFrom::End(0))
            .context("failed to seek bundle end")?;
        let footer_size = u64::try_from(FOOTER_SIZE).context("footer size overflow")?;
        if file_length < footer_size {
            bail!("truncated bundle: file is smaller than the {FOOTER_SIZE}-byte footer");
        }
        let footer_offset = file_length
            .checked_sub(footer_size)
            .context("footer offset underflow")?;
        inner
            .seek(SeekFrom::Start(footer_offset))
            .context("failed to seek bundle footer")?;
        let mut footer_bytes = [0u8; FOOTER_SIZE];
        inner
            .read_exact(&mut footer_bytes)
            .context("truncated bundle footer")?;

        let info = decode_footer(&footer_bytes)?;
        validate_layout(&info, footer_offset)?;
        verify_section(&mut inner, &info.executable, "executable")?;
        verify_section(&mut inner, &info.image, "image")?;
        verify_section(&mut inner, &info.manifest, "manifest")?;

        let manifest_bytes = read_section(&mut inner, &info.manifest, "manifest")?;
        let manifest =
            serde_json::from_slice(&manifest_bytes).context("bundle manifest is not valid JSON")?;

        Ok(Self {
            inner,
            info,
            manifest,
        })
    }

    pub fn info(&self) -> BundleInfo {
        self.info
    }

    pub fn manifest(&self) -> &Value {
        &self.manifest
    }

    pub fn copy_executable<W: Write>(&mut self, mut writer: W) -> Result<()> {
        copy_section(
            &mut self.inner,
            &self.info.executable,
            &mut writer,
            "executable",
        )
    }

    pub fn copy_image<W: Write>(&mut self, mut writer: W) -> Result<()> {
        copy_section(&mut self.inner, &self.info.image, &mut writer, "image")
    }

    pub fn copy_manifest<W: Write>(&mut self, mut writer: W) -> Result<()> {
        copy_section(
            &mut self.inner,
            &self.info.manifest,
            &mut writer,
            "manifest",
        )
    }

    pub fn into_inner(self) -> R {
        self.inner
    }
}

fn encode_footer(info: &BundleInfo) -> [u8; FOOTER_SIZE] {
    let mut bytes = [0u8; FOOTER_SIZE];
    bytes[..MAGIC.len()].copy_from_slice(&MAGIC);
    bytes[VERSION_OFFSET..VERSION_OFFSET + 4].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
    encode_section(
        &info.executable,
        &mut bytes[EXECUTABLE_OFFSET..EXECUTABLE_OFFSET + SECTION_SIZE],
    );
    encode_section(
        &info.image,
        &mut bytes[IMAGE_OFFSET..IMAGE_OFFSET + SECTION_SIZE],
    );
    encode_section(
        &info.manifest,
        &mut bytes[MANIFEST_OFFSET..MANIFEST_OFFSET + SECTION_SIZE],
    );
    bytes
}

fn encode_section(section: &BundleSection, out: &mut [u8]) {
    out[..8].copy_from_slice(&section.offset.to_le_bytes());
    out[8..16].copy_from_slice(&section.length.to_le_bytes());
    out[16..SECTION_SIZE].copy_from_slice(&section.sha256);
}

fn decode_footer(bytes: &[u8; FOOTER_SIZE]) -> Result<BundleInfo> {
    if bytes[..MAGIC.len()] != MAGIC {
        bail!("invalid bundle magic");
    }
    let version = u32::from_le_bytes(
        bytes[VERSION_OFFSET..VERSION_OFFSET + 4]
            .try_into()
            .expect("version field length"),
    );
    if version != FORMAT_VERSION {
        bail!("unsupported bundle format version {version} (expected {FORMAT_VERSION})");
    }
    Ok(BundleInfo {
        executable: decode_section(&bytes[EXECUTABLE_OFFSET..EXECUTABLE_OFFSET + SECTION_SIZE]),
        image: decode_section(&bytes[IMAGE_OFFSET..IMAGE_OFFSET + SECTION_SIZE]),
        manifest: decode_section(&bytes[MANIFEST_OFFSET..MANIFEST_OFFSET + SECTION_SIZE]),
    })
}

fn decode_section(bytes: &[u8]) -> BundleSection {
    let offset = u64::from_le_bytes(bytes[..8].try_into().expect("section offset field length"));
    let length = u64::from_le_bytes(
        bytes[8..16]
            .try_into()
            .expect("section length field length"),
    );
    let mut sha256 = [0u8; SHA256_SIZE];
    sha256.copy_from_slice(&bytes[16..SECTION_SIZE]);
    BundleSection {
        offset,
        length,
        sha256,
    }
}

fn validate_layout(info: &BundleInfo, footer_offset: u64) -> Result<()> {
    if info.executable.offset != 0 {
        bail!(
            "invalid executable offset {}: executable section must start at offset 0",
            info.executable.offset
        );
    }

    let executable_end = section_end(&info.executable, "executable")?;
    let image_end = section_end(&info.image, "image")?;
    let manifest_end = section_end(&info.manifest, "manifest")?;

    for (name, end) in [
        ("executable", executable_end),
        ("image", image_end),
        ("manifest", manifest_end),
    ] {
        if end > footer_offset {
            bail!(
                "invalid {name} section: end offset {end} exceeds payload boundary {footer_offset}"
            );
        }
    }

    check_overlap(
        &info.executable,
        executable_end,
        "executable",
        &info.image,
        image_end,
        "image",
    )?;
    check_overlap(
        &info.image,
        image_end,
        "image",
        &info.manifest,
        manifest_end,
        "manifest",
    )?;
    check_overlap(
        &info.executable,
        executable_end,
        "executable",
        &info.manifest,
        manifest_end,
        "manifest",
    )?;

    if info.image.offset != executable_end {
        bail!(
            "invalid image offset {}: expected {executable_end}",
            info.image.offset
        );
    }
    if info.manifest.offset != image_end {
        bail!(
            "invalid manifest offset {}: expected {image_end}",
            info.manifest.offset
        );
    }
    if manifest_end != footer_offset {
        bail!("invalid manifest end offset {manifest_end}: expected footer offset {footer_offset}");
    }

    Ok(())
}

fn section_end(section: &BundleSection, name: &str) -> Result<u64> {
    if section.length == 0 {
        bail!("invalid {name} section: length must not be zero");
    }
    section
        .offset
        .checked_add(section.length)
        .with_context(|| format!("invalid {name} section: offset plus length overflows u64"))
}

fn check_overlap(
    first: &BundleSection,
    first_end: u64,
    first_name: &str,
    second: &BundleSection,
    second_end: u64,
    second_name: &str,
) -> Result<()> {
    if first.offset < second_end && second.offset < first_end {
        bail!("invalid bundle layout: {first_name} and {second_name} sections overlap");
    }
    Ok(())
}

fn verify_section<R: Read + Seek>(
    reader: &mut R,
    section: &BundleSection,
    name: &str,
) -> Result<()> {
    reader
        .seek(SeekFrom::Start(section.offset))
        .with_context(|| format!("failed to seek {name} section"))?;
    let mut limited = (&mut *reader).take(section.length);
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; BUFFER_SIZE];
    let mut total = 0u64;

    loop {
        let read = limited
            .read(&mut buffer)
            .with_context(|| format!("failed to read {name} section"))?;
        if read == 0 {
            break;
        }
        let chunk_length = u64::try_from(read).context("section read length exceeds u64")?;
        total = total
            .checked_add(chunk_length)
            .context("section length overflow")?;
        hasher.update(&buffer[..read]);
    }

    if total != section.length {
        bail!(
            "truncated {name} section: expected {} bytes, read {total}",
            section.length
        );
    }

    let sha256: [u8; SHA256_SIZE] = hasher.finalize().into();
    if sha256 != section.sha256 {
        bail!("{name} section digest mismatch");
    }
    Ok(())
}

fn read_section<R: Read + Seek>(
    reader: &mut R,
    section: &BundleSection,
    name: &str,
) -> Result<Vec<u8>> {
    let length = usize::try_from(section.length)
        .with_context(|| format!("{name} section is too large for this platform"))?;
    reader
        .seek(SeekFrom::Start(section.offset))
        .with_context(|| format!("failed to seek {name} section"))?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length)
        .with_context(|| format!("failed to allocate {name} section buffer"))?;
    let mut limited = (&mut *reader).take(section.length);
    limited
        .read_to_end(&mut bytes)
        .with_context(|| format!("failed to read {name} section"))?;
    if bytes.len() != length {
        bail!(
            "truncated {name} section: expected {length} bytes, read {}",
            bytes.len()
        );
    }
    Ok(bytes)
}

fn copy_section<R: Read + Seek, W: Write>(
    reader: &mut R,
    section: &BundleSection,
    writer: &mut W,
    name: &str,
) -> Result<()> {
    reader
        .seek(SeekFrom::Start(section.offset))
        .with_context(|| format!("failed to seek {name} section"))?;
    let mut limited = (&mut *reader).take(section.length);
    let copied = std::io::copy(&mut limited, writer)
        .with_context(|| format!("failed to copy {name} section"))?;
    if copied != section.length {
        bail!(
            "truncated {name} section: expected {} bytes, copied {copied}",
            section.length
        );
    }
    Ok(())
}

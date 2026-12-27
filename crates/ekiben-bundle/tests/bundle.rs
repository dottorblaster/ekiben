use std::io::Cursor;

use appliance_bundle::{
    BundleReader, BundleWriter, FOOTER_SIZE, FORMAT_VERSION, MAGIC, SHA256_SIZE,
};
use serde_json::json;
use sha2::{Digest as _, Sha256};

const VERSION_OFFSET: usize = 8;
const EXECUTABLE_FOOTER_OFFSET: usize = 12;
const IMAGE_FOOTER_OFFSET: usize = 60;
const MANIFEST_FOOTER_OFFSET: usize = 108;

fn pattern(length: usize, seed: u8) -> Vec<u8> {
    (0..length)
        .map(|index| (index as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

fn sample_bundle() -> (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) {
    let executable = pattern(70_000, 7);
    let image = pattern(180_000, 19);
    let manifest_bytes = serde_json::to_vec(&json!({
        "schema": 1,
        "name": "test-appliance",
        "entrypoint": ["/bin/true"],
        "image": {"reference": "alpine:latest", "digest": "sha256:test"}
    }))
    .unwrap();

    let mut writer = BundleWriter::new(Vec::new());
    writer.write_executable(Cursor::new(&executable)).unwrap();
    writer.write_image(Cursor::new(&image)).unwrap();
    writer.write_manifest(&manifest_bytes).unwrap();
    let bundle = writer.finish().unwrap();
    (bundle, executable, image, manifest_bytes)
}

fn footer_start(bundle: &[u8]) -> usize {
    bundle.len() - FOOTER_SIZE
}

fn patch_u32(bundle: &mut [u8], relative_offset: usize, value: u32) {
    let start = footer_start(bundle) + relative_offset;
    bundle[start..start + 4].copy_from_slice(&value.to_le_bytes());
}

fn patch_u64(bundle: &mut [u8], relative_offset: usize, value: u64) {
    let start = footer_start(bundle) + relative_offset;
    bundle[start..start + 8].copy_from_slice(&value.to_le_bytes());
}

fn digest(bytes: &[u8]) -> [u8; SHA256_SIZE] {
    Sha256::digest(bytes).into()
}

#[test]
fn round_trips_and_streams_sections() {
    let (bundle, executable, image, manifest_bytes) = sample_bundle();
    let manifest: serde_json::Value = serde_json::from_slice(&manifest_bytes).unwrap();

    let executable_offset = 0u64;
    let executable_length = executable.len() as u64;
    let image_offset = executable_length;
    let image_length = image.len() as u64;
    let manifest_offset = image_offset + image_length;
    let manifest_length = manifest_bytes.len() as u64;
    let expected_total = executable.len() + image.len() + manifest_bytes.len() + FOOTER_SIZE;
    assert_eq!(bundle.len(), expected_total);

    let mut reader = BundleReader::open(Cursor::new(&bundle)).unwrap();
    let info = reader.info();
    assert_eq!(info.executable.offset, executable_offset);
    assert_eq!(info.executable.length, executable_length);
    assert_eq!(info.executable.sha256, digest(&executable));
    assert_eq!(info.image.offset, image_offset);
    assert_eq!(info.image.length, image_length);
    assert_eq!(info.image.sha256, digest(&image));
    assert_eq!(info.manifest.offset, manifest_offset);
    assert_eq!(info.manifest.length, manifest_length);
    assert_eq!(info.manifest.sha256, digest(&manifest_bytes));
    assert_eq!(reader.manifest(), &manifest);

    let mut copied_executable = Vec::new();
    reader.copy_executable(&mut copied_executable).unwrap();
    assert_eq!(copied_executable, executable);

    let mut copied_image = Vec::new();
    reader.copy_image(&mut copied_image).unwrap();
    assert_eq!(copied_image, image);

    let mut copied_manifest = Vec::new();
    reader.copy_manifest(&mut copied_manifest).unwrap();
    assert_eq!(copied_manifest, manifest_bytes);

    let footer = &bundle[bundle.len() - FOOTER_SIZE..];
    assert_eq!(&footer[..MAGIC.len()], &MAGIC);
    assert_eq!(
        u32::from_le_bytes(
            footer[VERSION_OFFSET..VERSION_OFFSET + 4]
                .try_into()
                .unwrap()
        ),
        FORMAT_VERSION
    );
}

#[test]
fn rejects_truncated_bundles() {
    let (bundle, _, _, _) = sample_bundle();

    assert!(BundleReader::open(Cursor::new(&bundle[..FOOTER_SIZE - 1])).is_err());
    assert!(BundleReader::open(Cursor::new(&bundle[..bundle.len() - 1])).is_err());
    assert!(BundleReader::open(Cursor::new(&bundle[..bundle.len() / 2])).is_err());

    let payload_end = footer_start(&bundle);
    let mut truncated_payload = bundle[..payload_end - 10].to_vec();
    truncated_payload.extend_from_slice(&bundle[payload_end..]);
    let error = BundleReader::open(Cursor::new(truncated_payload)).unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains("exceeds payload boundary"), "{message}");
}

#[test]
fn rejects_invalid_offsets_and_overlaps() {
    let (bundle, executable, image, manifest_bytes) = sample_bundle();
    let payload_end = footer_start(&bundle) as u64;

    let mut nonzero_executable_offset = bundle.clone();
    patch_u64(&mut nonzero_executable_offset, EXECUTABLE_FOOTER_OFFSET, 1);
    let error = BundleReader::open(Cursor::new(nonzero_executable_offset)).unwrap_err();
    assert!(
        format!("{error:#}").contains("invalid executable offset"),
        "{error:#}"
    );

    let mut out_of_bounds = bundle.clone();
    patch_u64(&mut out_of_bounds, IMAGE_FOOTER_OFFSET, payload_end);
    let error = BundleReader::open(Cursor::new(out_of_bounds)).unwrap_err();
    assert!(
        format!("{error:#}").contains("exceeds payload boundary"),
        "{error:#}"
    );

    let mut overflow = bundle.clone();
    patch_u64(&mut overflow, MANIFEST_FOOTER_OFFSET, u64::MAX - 2);
    let error = BundleReader::open(Cursor::new(overflow)).unwrap_err();
    assert!(format!("{error:#}").contains("overflows u64"), "{error:#}");

    let mut overlapping = bundle.clone();
    let image_offset = executable.len() as u64;
    patch_u64(&mut overlapping, MANIFEST_FOOTER_OFFSET, image_offset);
    let error = BundleReader::open(Cursor::new(overlapping)).unwrap_err();
    assert!(format!("{error:#}").contains("overlap"), "{error:#}");

    let mut zero_length = bundle.clone();
    patch_u64(&mut zero_length, IMAGE_FOOTER_OFFSET + 8, 0);
    let error = BundleReader::open(Cursor::new(zero_length)).unwrap_err();
    assert!(
        format!("{error:#}").contains("length must not be zero"),
        "{error:#}"
    );

    let mut gap = bundle.clone();
    patch_u64(&mut gap, IMAGE_FOOTER_OFFSET, executable.len() as u64 + 1);
    patch_u64(&mut gap, IMAGE_FOOTER_OFFSET + 8, image.len() as u64 - 1);
    let error = BundleReader::open(Cursor::new(gap)).unwrap_err();
    assert!(
        format!("{error:#}").contains("invalid image offset"),
        "{error:#}"
    );

    let mut wrong_length = bundle.clone();
    patch_u64(
        &mut wrong_length,
        MANIFEST_FOOTER_OFFSET + 8,
        manifest_bytes.len() as u64 + 1,
    );
    let error = BundleReader::open(Cursor::new(wrong_length)).unwrap_err();
    assert!(
        format!("{error:#}").contains("exceeds payload boundary"),
        "{error:#}"
    );
}

#[test]
fn rejects_unknown_versions() {
    let (bundle, _, _, _) = sample_bundle();

    for version in [0u32, 2, u32::MAX] {
        let mut modified = bundle.clone();
        patch_u32(&mut modified, VERSION_OFFSET, version);
        let error = BundleReader::open(Cursor::new(modified)).unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("unsupported bundle format version"),
            "{message}"
        );
        assert!(message.contains(&version.to_string()), "{message}");
    }
}

#[test]
fn rejects_corrupted_payloads_and_magic() {
    let (bundle, executable, image, manifest_bytes) = sample_bundle();
    let image_start = executable.len();
    let manifest_start = image_start + image.len();

    for (position, section) in [
        (0, "executable"),
        (image_start + image.len() / 2, "image"),
        (manifest_start + manifest_bytes.len() / 2, "manifest"),
    ] {
        let mut modified = bundle.clone();
        modified[position] ^= 0xff;
        let error = BundleReader::open(Cursor::new(modified)).unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains(&format!("{section} section digest mismatch")),
            "{message}"
        );
    }

    let mut bad_magic = bundle.clone();
    let footer = footer_start(&bad_magic);
    bad_magic[footer] ^= 0xff;
    let error = BundleReader::open(Cursor::new(bad_magic)).unwrap_err();
    assert!(
        format!("{error:#}").contains("invalid bundle magic"),
        "{error:#}"
    );
}

#[test]
fn rejects_invalid_manifest_and_empty_sections() {
    let mut writer = BundleWriter::new(Vec::new());
    writer.write_executable(Cursor::new(b"executable")).unwrap();
    writer.write_image(Cursor::new(b"image")).unwrap();

    let error = writer.write_manifest(b"not json").unwrap_err();
    assert!(
        format!("{error:#}").contains("manifest is not valid JSON"),
        "{error:#}"
    );

    let mut empty_executable_writer = BundleWriter::new(Vec::new());
    empty_executable_writer
        .write_executable(Cursor::new(b""))
        .unwrap_err();

    let mut empty_image_writer = BundleWriter::new(Vec::new());
    empty_image_writer
        .write_executable(Cursor::new(b"executable"))
        .unwrap();
    empty_image_writer
        .write_image(Cursor::new(b""))
        .unwrap_err();

    let mut empty_manifest_writer = BundleWriter::new(Vec::new());
    empty_manifest_writer
        .write_executable(Cursor::new(b"executable"))
        .unwrap();
    empty_manifest_writer
        .write_image(Cursor::new(b"image"))
        .unwrap();
    let error = empty_manifest_writer.write_manifest(b"").unwrap_err();
    assert!(
        format!("{error:#}").contains("must not be empty"),
        "{error:#}"
    );
}

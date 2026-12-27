# Appliance bundle format

The appliance bundle is a single file with four contiguous sections:

```text
+--------------------------+
| native executable prefix |
+--------------------------+
| guest image archive      |
+--------------------------+
| JSON manifest            |
+--------------------------+
| fixed-size footer        |
+--------------------------+
```

The native executable prefix begins at offset `0` and is immediately followed by
the guest image archive, the JSON manifest, and the footer, with no gaps or
padding between sections. Offsets in the footer are absolute file offsets. All
multi-byte integers are unsigned and encoded in little-endian byte order.

## Format version

The current format version is `1`. Version `1` footers are always exactly `156`
bytes. A reader must reject any footer version it does not support.

## Footer layout

The footer is the last `156` bytes of the file. It contains no implicit
padding: every field is serialized at the exact byte offset listed below.

| Byte range | Size | Field |
| --- | ---: | --- |
| `0..8` | 8 | Magic bytes: `APPLBNDL` (`41 50 50 4c 42 4e 44 4c`) |
| `8..12` | 4 | Format version (`1`) |
| `12..20` | 8 | Executable prefix offset |
| `20..28` | 8 | Executable prefix length |
| `28..60` | 32 | Executable prefix SHA-256 digest |
| `60..68` | 8 | Guest image archive offset |
| `68..76` | 8 | Guest image archive length |
| `76..108` | 32 | Guest image archive SHA-256 digest |
| `108..116` | 8 | JSON manifest offset |
| `116..124` | 8 | JSON manifest length |
| `124..156` | 32 | JSON manifest SHA-256 digest |

Each SHA-256 digest covers the exact bytes of its section (`offset` for
`length` bytes). Digests are stored as raw 32-byte values, not hexadecimal text.

The manifest section must contain valid UTF-8 JSON. Version `1` treats the JSON
value as an opaque manifest and does not require particular fields.

## Layout validation

Before returning or copying any payload section, a reader validates the
footer and section geometry:

- The file must contain at least a complete `156`-byte footer.
- The magic bytes must match `APPLBNDL` and the version must be supported.
- Each section length must be non-zero.
- `offset + length` is computed with checked 64-bit arithmetic and must not
  overflow.
- The executable prefix must start at offset `0`.
- Every section must end at or before the start of the footer.
- The image archive must start where the executable prefix ends, the manifest
  must start where the image archive ends, and the manifest must end where the
  footer starts.
- Section ranges must not overlap.
- Each section digest must match a streaming SHA-256 pass over that section's
  bytes.
- The manifest section must parse as JSON after its digest matches.

Payload data is never read into memory as a whole for digest validation or
copying. Writers and readers process executable, image, and manifest data in
fixed-size chunks. Only the JSON manifest is parsed into memory, after its
offset, length, overlap checks, and digest have been validated.

## Integrity and trust

SHA-256 verification detects accidental or unsolicited modification of the
sections relative to the footer. It does not authenticate the bundle
publisher: anyone able to rewrite a bundle can also replace its footer digests.
Publisher authentication requires an external signature or trusted digest that
is not part of format version `1`.

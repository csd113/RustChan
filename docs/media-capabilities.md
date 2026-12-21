# Uploads and media previews

RustChan accepts pictures, video, audio, and optional PDFs or other files. The
site owner chooses which types each board allows. A preview is the thumbnail,
waveform, or converted version shown beside a post; a valid upload can remain
downloadable even when RustChan cannot generate its preview.

[All guides](../README.md#documentation) · [Install FFmpeg](../SETUP.md#install-ffmpeg) · [Administration](administration.md)

## What works without extra tools?

Built-in Rust libraries process common images, GIF/WebP animation, HEIC/HEIF,
many audio waveforms, and simple PDF previews. FFmpeg adds video thumbnails,
video conversion, and audio formats the built-in decoders do not cover. It is
optional unless the operator enables `require_ffmpeg`.

Common supported uploads include JPEG, PNG, GIF, WebP, HEIC/HEIF, BMP, TIFF,
MP4, WebM, MP3, OGG, FLAC, WAV, M4A, and AAC. The container and codec inside a file
matter as well as its extension. SVG uploads are rejected because they can
contain executable content. Generated SVG placeholders are separate.

If a valid file has no supported preview path, RustChan can keep the original
and show a placeholder. Missing FFmpeg or codecs does not make every upload
fail. Check startup capability warnings and the board's upload settings first.

## Reading Markdown attachments

Choose **Read** on a post with a `.md` attachment to open its headings, lists,
tables, quotes and code blocks in a separate reader. **Download original** uses
the same file and download URL as before. Both actions require access to the
board, even when someone shares a direct link.

Uploading Markdown uses the existing file policy. The site must enable
`enable_any_file_uploads_feature` and the board must have **Allow any file
uploads** enabled. Strict metadata-safe uploads still reject generic files. Enabling
these settings also allows other file types. Existing attachments remain
readable if the board later disables new uploads.

The reader accepts UTF-8 text up to 128 KiB. It displays HTML as text, allows
only HTTP and HTTPS links, and omits images and embedded resources. If a file
is too large, invalid or too complex to render, use **Download original**.

## Strict metadata-safe uploads (optional)

In **Admin → Boards → uploads & post features**, enable **Strict metadata-safe
uploads** for an individual board and save. It is off for new and upgraded
boards. It applies immediately to new posts and replies, including alternate
upload slots, with the same behavior on Windows, Unix and Tor. It uses the
built-in Rust image pipeline, needs no external tool, and makes no network calls.

| Uploaded format | Strict policy |
| --- | --- |
| JPEG, static PNG, BMP, static WebP | Decode and losslessly re-encode pixels into a fresh WebP, even if larger than the source. Bake supported orientation into the pixels. |
| GIF, animated WebP | Rebuild every composited frame, preserving supported transparency, frame timing and repetition. Reject a failed later frame, unsupported loop count, or oriented WebP animation rather than flattening it. |
| APNG, TIFF, HEIC/HEIF | Reject: the current pipeline cannot promise preservation of all animation, pages, or auxiliary/container presentation data. Re-export a still as PNG/JPEG/WebP, or animation as GIF/WebP. |
| Video, all audio (including image-plus-audio), PDF, SVG, arbitrary files | Reject: these formats have no strict sanitizer. This overrides the board's other upload permissions, including any-file uploads, regardless of FFmpeg availability. |

Only successfully encoded WebP images reach publication; EXIF, XMP, ICC,
comments, other source ancillary blocks and trailing bytes are not copied. A
codec, deadline or output-budget failure rejects the upload with a safe message;
there is **no fallback to original bytes**. Filesystem failures remain private
server errors. Temporary conversions are cleaned on failure, and successful
outputs still have to fit the board's image size limit. Strict posts bypass
historical deduplication because old cache entries have no sanitization proof;
this costs additional processing and disk space for repeat uploads.

The limits and rendering tradeoffs below still apply: WebP is 8-bit, source
profiles are stripped without general ICC-to-sRGB color conversion, and some
inputs may render differently. GIF delays must be representable in WebP. The
existing native-codec memory and cooperative-timeout limits are unchanged.

This is an **embedded metadata policy**, not an anonymity guarantee. It does not
remove faces, text, watermarks, hidden pixel content or other identifying image
content, nor change original displayed filenames, post text or network exposure.
Review those separately before posting.

Existing posts, files, queued work, banners, favicons and restored historical
media are not rewritten or certified by this switch. Take a normal backup before
upgrading: the recognized older database schema is migrated transactionally,
with existing boards defaulting to off. Full backups and new board exports
preserve the setting. Older board manifests lack it and restore with it off;
review the setting after restoring an old backup. Historical originals in
backups are not sanitized. Older binaries do not understand the new schema;
roll back using your pre-upgrade backup rather than opening it with an old binary.

## If an upload reports a storage error

An unwritable destination rejects the upload before the new post is committed.
If storage fails afterward, the response identifies the saved post and warns
that its attachment could not be published. Check that post before submitting
again. Restore storage access, preserve staged files and the database together,
and restart RustChan to replay the retained upload journal.

## Processing reference

This table describes coverage, not a guarantee that every file with an extension
will decode. RustChan checks content rather than trusting filenames.

| Input or operation | Backend | Coverage and limits |
| --- | --- | --- |
| JPEG, PNG, BMP, TIFF, static WebP | `image` and EXIF parsing | Generated conversions/thumbnails apply resizing, orientation, alpha handling, metadata stripping, and lossless WebP encoding. Original WebP and a smaller original PNG can be retained with original metadata. SVG uploads are rejected; generated SVG placeholders are separate. |
| GIF and animated WebP | Rust compositor, resizer, and WebP writer | Composited frames, disposal, transparency, timing, and loops. Preserve a valid original GIF when its finite loop count cannot be represented by WebP. |
| HEIC/HEIF still images | `heic-rs` | Tiled primary pictures, container rotation, and auxiliary alpha. General HDR gain-map rendering and every ICC/EXIF combination are not supported. |
| Container classification and primary codec | Symphonia and bounded container validators | MP4/M4A, Matroska/WebM, Ogg, and common audio signatures. Unsupported audio-container mappings can use the explicit FFmpeg probe compatibility path. |
| PCM, MP1/2/3, FLAC, Vorbis, ALAC, AAC-LC waveforms | Symphonia | Streaming channel-mean envelopes. AAC-LC MP4 supports ordered, unit-rate forward edit ranges and empty edits; unsupported presentation edits select compatibility after validation. |
| Opus waveforms | `opus-pure` with Rust framing/mapping | Supported mono/stereo/surround mappings: Ogg families 0/1 and supported single-stream-container family 255. Other container/mapping combinations can require compatibility or be rejected. |
| HE-AAC/SBR/parametric stereo, Speex, AC-3, other uncovered audio | FFmpeg compatibility | Requires the corresponding installed decoder. Explicit unsupported capabilities may select fallback; corruption, I/O, cancellation, internal errors, and resource failures do not. |
| Bounded vector/text PDF first page | Hayro, embedded standard fonts, bounded Flate expansion | Small flat resource trees and supported vector/text operations, including supported compressed streams. Aggregate source/expanded content is limited to 2 MiB and the flat page tree to 4,096 objects. |
| Complex PDF | Built-in SVG preview | Inline/embedded images, embedded fonts, encryption, nested resource graphs, and other unbudgeted features retain the original PDF with a placeholder. |
| Video thumbnail | FFmpeg followed by Rust image processing | FFmpeg extracts a PNG frame; Rust encodes the WebP thumbnail. No FFmpeg WebP encoder is required. |
| Video conversion | FFmpeg | VP9/Opus WebM output requires `libvpx-vp9`, `libopus`, and a WebM muxer. Compatible VP8/VP9 WebM with Opus/Vorbis audio is preserved. AV1 input requires an AV1 decoder; output remains VP9/Opus. |

Banners share the image/animation pipeline but have their own size and frame
limits; see [banner artwork](administration.md#banners-and-appearance).
The [AAC patch](../vendor/symphonia-codec-aac/RUSTCHAN-PATCH.md) detects in-band
SBR and requests FFmpeg compatibility instead of publishing incomplete AAC-LC
core audio. It does not reconstruct SBR.

### Image and metadata limits

Initial validation rejects bad headers, first-frame decode failures, and
excessive dimensions. Conversion failures can retain the original, with separate
logs for unsupported content, malformed data, resource limits, and I/O errors.
That fallback includes later GIF-frame corruption; retained WebP animations are
checked through their first frame, not exhaustively.

Generated conversions and thumbnails strip metadata, but retained originals can
still contain it. JPEG metadata removal preserves compressed scan data and keeps
only a fresh orientation tag and, when needed, the fixed Adobe color-transform
marker. A normalization failure can retain original bytes and metadata. Do not
assume that every served upload has had identifying metadata removed.

Orientation is applied once before conversion/resizing. Resizing uses associated
alpha at 16-bit precision with the Triangle filter. General ICC-to-sRGB conversion
and linear-light filtering are not implemented; converted files strip profiles.
The PNG path does not preserve APNG animation, and high-bit-depth input becomes
8-bit WebP.

### Resource boundaries

Decoded dimensions, animation frames, audio samples/packets, container work,
PDF syntax/expansion, queues, and active media work are bounded. FFmpeg output,
deadlines, and descendant-process cleanup are handled in
[`src/media/process.rs`](../src/media/process.rs) and
[`src/workers/mod.rs`](../src/workers/mod.rs). Workers retain up to 64 KiB
from each output pipe and drain both under the job deadline. On Unix, cleanup
signals the isolated process group directly. No production path invokes
`ffprobe` or an external image/PDF renderer.

`ffmpeg_timeout_secs` also sets a cooperative deadline across native image
validation, conversion, and thumbnails. Animation traversal is limited to
400 million decoded canvas pixels and 10,000 frames. Generated image writers and
spools are limited to 256 MiB, reduced to the upload image limit during uploads.
Temporary outputs are cleaned after failure and published atomically. HEIC
preflight checks every SPS, including duplicate IDs, and actual NAL headers in
primary/alpha grid tiles before allocating pictures.

Native codecs run inside the RustChan process. A codec call can exceed a deadline;
these limits cannot forcibly cancel it or contain a release-mode abort. Encoder
buffers and simultaneous decoder/resizer/compositor buffers are not covered by
one total allocation ceiling. Alpha filtering uses an eight-byte source-pixel
buffer, so large transparent images can use substantial memory. See
[security limits](../SECURITY.md#operational-security).

## Preview storage and delivery

Upload processing or durable background jobs generate previews. Still thumbnails
fit a square of `thumb_size` (default 250×250) without enlarging small images;
animation previews use the first composited frame. Pages and thumbnail requests
use stored files, without decoding or regenerating media on every request.

Heavy conversions use durable jobs. Publication validates output and coordinates
database references with filesystem operations that can be replayed after a
restart. A completed video conversion can redirect an old original URL to the
new artifact. See [database coordination](sqlite-engineering.md#transactions-and-filesystem-coordination).

Delivery checks board permissions and filesystem containment, then streams the
file. Public UUID media uses immutable caching; password-protected media requires
private revalidation, and media errors use private no-store. Preserve those
boundaries in [`src/server/handlers/board/media.rs`](../src/server/handlers/board/media.rs).
Backend routing lives in [`src/media/`](../src/media/) and
[`src/workers/mod.rs`](../src/workers/mod.rs).

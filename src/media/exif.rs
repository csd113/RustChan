/// Read the EXIF Orientation tag from JPEG bytes.
///
/// Returns `1` when the tag is missing or unreadable.
#[must_use]
pub fn read_exif_orientation(data: &[u8]) -> u32 {
    use std::io::Cursor;
    let Ok(exif) = exif::Reader::new().read_from_container(&mut Cursor::new(data)) else {
        return 1;
    };
    exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY)
        .and_then(|f| {
            if let exif::Value::Short(v) = &f.value {
                v.first().copied().map(u32::from)
            } else {
                None
            }
        })
        .unwrap_or(1)
}

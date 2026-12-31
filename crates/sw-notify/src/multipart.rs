use crate::Image;

/// A picture that goes with a message.
#[derive(Clone, Copy)]
pub(crate) struct File<'a> {
    pub name: &'static str,
    pub media_type: &'static str,
    pub bytes: &'a [u8],
}

impl<'a> From<&'a Image> for File<'a> {
    fn from(image: &'a Image) -> Self {
        Self {
            name: image.media_type.filename(),
            media_type: image.media_type.media_type_str(),
            bytes: &image.bytes,
        }
    }
}

const DEFAULT_BOUNDARY: &str = "nvr-notify-pushover-7f4c9a2e1b8d";

/// A form of `fields`, then `files`, each under the name `file_field`.
pub(crate) fn form_data(
    fields: &[(&str, &str)],
    file_field: &str,
    files: &[File<'_>],
) -> (String, Vec<u8>) {
    let boundary = pick_boundary(fields, files);
    let body = encode_multipart(&boundary, fields, file_field, files);
    (format!("multipart/form-data; boundary={boundary}"), body)
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

fn pick_boundary(fields: &[(&str, &str)], files: &[File<'_>]) -> String {
    let mut boundary = DEFAULT_BOUNDARY.to_owned();
    let mut suffix = 0u64;
    loop {
        let needle = boundary.as_bytes();
        let collision = fields
            .iter()
            .any(|(_, value)| contains_bytes(value.as_bytes(), needle))
            || files.iter().any(|file| contains_bytes(file.bytes, needle));
        if !collision {
            return boundary;
        }
        suffix = suffix.wrapping_add(1);
        boundary = format!("{DEFAULT_BOUNDARY}-{suffix:x}");
    }
}

fn encode_multipart(
    boundary: &str,
    fields: &[(&str, &str)],
    file_field: &str,
    files: &[File<'_>],
) -> Vec<u8> {
    let extra: usize = files.iter().map(|file| file.bytes.len() + 128).sum();
    let mut out = Vec::with_capacity(512 + extra);
    for (name, value) in fields {
        out.extend_from_slice(b"--");
        out.extend_from_slice(boundary.as_bytes());
        out.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(b"\"\r\n\r\n");
        out.extend_from_slice(value.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    for file in files {
        out.extend_from_slice(b"--");
        out.extend_from_slice(boundary.as_bytes());
        out.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
        out.extend_from_slice(file_field.as_bytes());
        out.extend_from_slice(b"\"; filename=\"");
        out.extend_from_slice(file.name.as_bytes());
        out.extend_from_slice(b"\"\r\nContent-Type: ");
        out.extend_from_slice(file.media_type.as_bytes());
        out.extend_from_slice(b"\r\n\r\n");
        out.extend_from_slice(file.bytes);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"--");
    out.extend_from_slice(boundary.as_bytes());
    out.extend_from_slice(b"--\r\n");
    out
}

//! Image attachments on a chat message (J2-01): the caps, the wire shape and the validator.
//!
//! The daemon is the authority on every cap; the desktop mirrors them only to refuse early. An image
//! must begin with the signature of its declared type, so a file renamed to a supported type is
//! refused. Every violation is `InvalidParams` and names its rule, never the image's bytes or its
//! declared type.

use super::conversation_files::ATTACHMENTS_DIR;
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use orchestrator_agents::ImageInput;
use orchestrator_ipc::RpcError;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Most images one message carries.
pub(crate) const MAX_IMAGES_PER_MESSAGE: usize = 3;
/// Most decoded bytes one image carries.
pub(crate) const MAX_IMAGE_BYTES: usize = 4 * 1024 * 1024;
/// Most decoded bytes one message carries across its attachments, images and files together. Their base64
/// text stays under the IPC frame.
pub(crate) const MAX_ATTACHMENT_BYTES_PER_MESSAGE: usize = 8 * 1024 * 1024;
/// The longest base64 text an image at `MAX_IMAGE_BYTES` can have: four characters per three bytes.
const MAX_IMAGE_TEXT_BYTES: usize = MAX_IMAGE_BYTES.div_ceil(3) * 4;
const MIB: usize = 1024 * 1024;

/// The code that leads the refusal of a send or turn whose agent cannot take its images.
pub(crate) const IMAGES_UNSUPPORTED: &str = "images_unsupported";

/// The image types a message may carry, by declared mime type.
const ALLOWED_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// One image as the desktop sends it: its declared type, and its bytes as standard base64 without a
/// `data:` prefix.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImageParam {
    pub(crate) mime_type: String,
    pub(crate) data: String,
}

/// Checks a message's images and decodes them. Violations are `InvalidParams` and name the rule.
pub(crate) fn validate_images(images: &[ImageParam]) -> Result<Vec<ImageInput>, RpcError> {
    if images.is_empty() || images.len() > MAX_IMAGES_PER_MESSAGE {
        return Err(invalid(format!(
            "images_invalid: send 1 to {MAX_IMAGES_PER_MESSAGE} images per message."
        )));
    }
    let mut decoded = Vec::with_capacity(images.len());
    let mut total = 0;
    for (index, image) in images.iter().enumerate() {
        let image = decode(index + 1, image)?;
        total += image.data.len();
        if total > MAX_ATTACHMENT_BYTES_PER_MESSAGE {
            return Err(invalid(format!(
                "images_too_large: together they are larger than {} MiB.",
                MAX_ATTACHMENT_BYTES_PER_MESSAGE / MIB
            )));
        }
        decoded.push(image);
    }
    Ok(decoded)
}

/// Decodes image `number`, counted from one, and checks its type, size and signature.
fn decode(number: usize, image: &ImageParam) -> Result<ImageInput, RpcError> {
    let too_large = || {
        invalid(format!(
            "images_too_large: image {number} is larger than {} MiB.",
            MAX_IMAGE_BYTES / MIB
        ))
    };
    if !ALLOWED_TYPES.contains(&image.mime_type.as_str()) {
        return Err(invalid(format!(
            "images_invalid: image {number} is not png, jpeg, gif or webp."
        )));
    }
    // Checked before decoding, so a huge text is refused without being decoded.
    if image.data.len() > MAX_IMAGE_TEXT_BYTES {
        return Err(too_large());
    }
    let data = STANDARD
        .decode(&image.data)
        .map_err(|_| invalid(format!("images_invalid: image {number} is not standard base64.")))?;
    if data.is_empty() {
        return Err(invalid(format!("images_invalid: image {number} is empty.")));
    }
    if data.len() > MAX_IMAGE_BYTES {
        return Err(too_large());
    }
    if !has_signature(&image.mime_type, &data) {
        return Err(invalid(format!(
            "images_invalid: image {number} does not match its declared type."
        )));
    }
    Ok(ImageInput {
        mime_type: image.mime_type.clone(),
        data,
    })
}

/// Whether `data` begins with the signature of `mime_type`.
fn has_signature(mime_type: &str, data: &[u8]) -> bool {
    match mime_type {
        "image/png" => data.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
        "image/jpeg" => data.starts_with(&[0xFF, 0xD8, 0xFF]),
        "image/gif" => data.starts_with(b"GIF8"),
        "image/webp" => data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP".as_slice()),
        _ => false,
    }
}

/// Writes each image of a message into `root`'s attachments directory, as the files Codex reads with `-i`.
/// It returns their paths in position order. A file is never written over another.
pub(crate) fn write_images(root: &Path, images: &[ImageInput]) -> std::io::Result<Vec<PathBuf>> {
    let dir = root.join(ATTACHMENTS_DIR);
    std::fs::create_dir_all(&dir)?;
    images
        .iter()
        .enumerate()
        .map(|(index, image)| -> std::io::Result<PathBuf> {
            let path = dir.join(stored_image_name(index + 1, &image.mime_type));
            let mut out = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            out.write_all(&image.data)?;
            Ok(path)
        })
        .collect()
}

/// The name an image is stored under: its position in the message, and an extension for its type.
fn stored_image_name(position: usize, mime_type: &str) -> String {
    let extension = mime_type.strip_prefix("image/").unwrap_or("bin");
    format!("image-{position}.{extension}")
}

fn invalid(message: String) -> RpcError {
    RpcError::InvalidParamsDetail(message)
}

/// The message of a send whose agent cannot take its images on the route it runs. It leads with the
/// code, names the agent and says what to do. `reason` is the daemon's own sentence.
pub(crate) fn images_unsupported_message(agent: &str, reason: &str) -> String {
    format!(
        "{IMAGES_UNSUPPORTED}: {agent} cannot take images for this message. {reason} \
         Remove the images or choose another agent."
    )
}

/// The message of images sent with queue or steer delivery. Images travel only to an idle conversation.
pub(crate) fn images_not_queueable_message() -> String {
    "images_not_queueable: images can only be sent to an idle conversation. Wait for the reply to \
     finish, or remove the images."
        .to_owned()
}

/// Checks a task message's pictures and decodes them. Their base64 text must fit the frame OMP reads with the
/// message beside it, so the pictures of one message take at most `IMAGE_TEXT_BUDGET` between them.
pub(crate) fn validate_task_images(images: &[ImageParam]) -> Result<Vec<ImageInput>, RpcError> {
    let decoded = validate_images(images)?;
    let text: usize = images.iter().map(|image| image.data.len()).sum();
    if text > orchestrator_agents::omp::IMAGE_TEXT_BUDGET {
        return Err(invalid(format!(
            "images_too_large: together they are larger than {} KiB, the most OMP takes in one message",
            orchestrator_agents::omp::IMAGE_TEXT_BUDGET / 1024
        )));
    }
    Ok(decoded)
}

/// The message of pictures sent to a task that is not waiting for its next message. A running task keeps its
/// messages text-only, so the pictures travel only to a task that starts a run with them.
pub(crate) fn task_images_not_queueable_message() -> String {
    "images_not_queueable: pictures can only be sent to a task that is waiting for a message. Wait for \
     the agent to finish, or remove the pictures."
        .to_owned()
}

/// The message of pictures sent to a task whose agent cannot take them on its task route.
pub(crate) fn task_images_unsupported_message(agent: &str) -> String {
    format!(
        "{IMAGES_UNSUPPORTED}: {agent} cannot take pictures for a task message. Remove the pictures \
         to send the text."
    )
}

/// The message of pictures that would take more than one OMP frame's budget together with the pictures already
/// waiting for the task. The message is refused, and nothing is written.
pub(crate) fn task_images_full_message() -> String {
    format!(
        "images_too_large: the pictures waiting for this task and these would take more than {} KiB together, the most OMP takes in one message. Wait for the agent to read the waiting message, then send these.",
        orchestrator_agents::omp::IMAGE_TEXT_BUDGET / 1024
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0];
    const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0, 0];
    const GIF: &[u8] = b"GIF89a\x01\x00";
    const WEBP: &[u8] = b"RIFF\x0c\x00\x00\x00WEBPVP8 ";

    fn image(mime_type: &str, bytes: &[u8]) -> ImageParam {
        ImageParam {
            mime_type: mime_type.to_owned(),
            data: STANDARD.encode(bytes),
        }
    }

    /// The message of a refused batch. Panics when the batch is accepted or refused another way.
    fn refusal(images: &[ImageParam]) -> String {
        match validate_images(images) {
            Err(RpcError::InvalidParamsDetail(message)) => {
                assert!(
                    !message.starts_with(IMAGES_UNSUPPORTED)
                        && !message.starts_with("images_not_queueable"),
                    "a validation refusal must not lead with a refusal code: {message}"
                );
                message
            }
            Err(other) => panic!("not a validation refusal: {other:?}"),
            Ok(_) => panic!("the batch was accepted"),
        }
    }

    #[test]
    fn accepts_each_allowed_type_with_its_signature() {
        for (mime_type, bytes) in [
            ("image/png", PNG),
            ("image/jpeg", JPEG),
            ("image/gif", GIF),
            ("image/webp", WEBP),
        ] {
            let decoded = validate_images(&[image(mime_type, bytes)]).unwrap();
            assert_eq!(decoded.len(), 1);
            assert_eq!(decoded[0].mime_type, mime_type);
            assert_eq!(decoded[0].data, bytes);
        }
    }

    #[test]
    fn refuses_a_count_outside_one_to_three() {
        assert!(refusal(&[]).starts_with("images_invalid: send 1 to 3 images"));
        let four = [
            image("image/png", PNG),
            image("image/png", PNG),
            image("image/png", PNG),
            image("image/png", PNG),
        ];
        assert!(refusal(&four).starts_with("images_invalid: send 1 to 3 images"));
        let three = [
            image("image/png", PNG),
            image("image/png", PNG),
            image("image/png", PNG),
        ];
        assert_eq!(validate_images(&three).unwrap().len(), 3);
    }

    #[test]
    fn refuses_a_type_outside_the_allow_list() {
        assert_eq!(
            refusal(&[image("image/bmp", b"BM\x00\x00")]),
            "images_invalid: image 1 is not png, jpeg, gif or webp."
        );
    }

    #[test]
    fn refuses_bytes_that_do_not_match_the_declared_type() {
        assert_eq!(
            refusal(&[image("image/png", JPEG)]),
            "images_invalid: image 1 does not match its declared type."
        );
        assert_eq!(
            refusal(&[image("image/gif", PNG)]),
            "images_invalid: image 1 does not match its declared type."
        );
        assert_eq!(
            refusal(&[image("image/webp", b"RIFF\x0c\x00\x00\x00WAVEfmt ")]),
            "images_invalid: image 1 does not match its declared type."
        );
    }

    #[test]
    fn refuses_text_that_is_not_standard_base64() {
        let not_base64 = ImageParam {
            mime_type: "image/png".to_owned(),
            data: "not base64!".to_owned(),
        };
        assert_eq!(refusal(&[not_base64]), "images_invalid: image 1 is not standard base64.");
        let prefixed = ImageParam {
            mime_type: "image/png".to_owned(),
            data: format!("data:image/png;base64,{}", STANDARD.encode(PNG)),
        };
        assert_eq!(refusal(&[prefixed]), "images_invalid: image 1 is not standard base64.");
        let trailing_newline = ImageParam {
            mime_type: "image/png".to_owned(),
            data: format!("{}\n", STANDARD.encode(PNG)),
        };
        assert_eq!(
            refusal(&[trailing_newline]),
            "images_invalid: image 1 is not standard base64."
        );
    }

    #[test]
    fn refuses_an_empty_image() {
        let empty = ImageParam {
            mime_type: "image/png".to_owned(),
            data: String::new(),
        };
        assert_eq!(refusal(&[empty]), "images_invalid: image 1 is empty.");
    }

    #[test]
    fn caps_each_image_at_four_mebibytes() {
        let mut exact = PNG.to_vec();
        exact.resize(MAX_IMAGE_BYTES, 0);
        let decoded = validate_images(&[image("image/png", &exact)]).unwrap();
        assert_eq!(decoded[0].data.len(), MAX_IMAGE_BYTES);
        let mut over = PNG.to_vec();
        over.resize(MAX_IMAGE_BYTES + 1, 0);
        assert_eq!(
            refusal(&[image("image/png", &over)]),
            "images_too_large: image 1 is larger than 4 MiB."
        );
    }

    #[test]
    fn caps_a_message_at_eight_mebibytes_across_its_images() {
        let mut three_mib = PNG.to_vec();
        three_mib.resize(3 * MIB, 0);
        let three = [
            image("image/png", &three_mib),
            image("image/png", &three_mib),
            image("image/png", &three_mib),
        ];
        assert_eq!(
            refusal(&three),
            "images_too_large: together they are larger than 8 MiB."
        );
        let mut four_mib = PNG.to_vec();
        four_mib.resize(MAX_IMAGE_BYTES, 0);
        let two = [image("image/png", &four_mib), image("image/png", &four_mib)];
        assert_eq!(validate_images(&two).unwrap().len(), 2);
    }

    #[test]
    fn webp_needs_both_riff_and_webp_markers() {
        assert_eq!(
            validate_images(&[image("image/webp", WEBP)]).unwrap().len(),
            1
        );
        assert_eq!(
            refusal(&[image("image/webp", b"RIFF\x0c\x00\x00\x00WAVE")]),
            "images_invalid: image 1 does not match its declared type."
        );
    }

    #[test]
    fn refusal_messages_lead_with_their_code() {
        let unsupported = images_unsupported_message("codex", "The agent takes no images.");
        assert!(unsupported.starts_with("images_unsupported: codex cannot take images"));
        assert!(unsupported.ends_with("Remove the images or choose another agent."));
        assert!(images_not_queueable_message()
            .starts_with("images_not_queueable: images can only be sent to an idle conversation"));
    }

    #[test]
    fn write_images_stores_each_image_as_a_file_in_position_order() {
        let dir = tempfile::tempdir().unwrap();
        let images = [
            ImageInput {
                mime_type: "image/png".into(),
                data: b"first".to_vec(),
            },
            ImageInput {
                mime_type: "image/jpeg".into(),
                data: b"second".to_vec(),
            },
        ];
        let paths = write_images(dir.path(), &images).unwrap();
        assert_eq!(paths.len(), 2);
        assert_eq!(std::fs::read(&paths[0]).unwrap(), b"first");
        assert_eq!(std::fs::read(&paths[1]).unwrap(), b"second");
        assert_eq!(
            paths[1].file_name().and_then(|name| name.to_str()),
            Some("image-2.jpeg")
        );
    }

    #[test]
    fn task_pictures_together_must_fit_the_frame_omp_reads_beside_their_message() {
        let picture = || {
            let mut bytes = PNG.to_vec();
            bytes.resize(400 * 1024, 0);
            image("image/png", &bytes)
        };
        // One picture of 400 KiB is about 533 KiB of base64, which fits the budget. Two take about 1 MiB.
        assert!(validate_task_images(&[picture()]).is_ok());
        match validate_task_images(&[picture(), picture()]) {
            Err(RpcError::InvalidParamsDetail(message)) => {
                assert!(message.contains("together"), "{message}");
            }
            Err(other) => panic!("not a validation refusal: {other:?}"),
            Ok(_) => panic!("two pictures past the frame budget were accepted"),
        }
    }
}

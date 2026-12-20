use rocket::data::{Data, ToByteUnit};

use crate::{get_parsed_args, retention};

// Currently I know only these, if you need another file type feel free to add them
// and possibly make a PR
const SUPPORTED_MIMETYPES: [&str; 4] = [
    "application/json",
    "application/xml",
    "application/mbox",
    "application/x-shellscript",
];

// text/x-tex: Rust detect PDF file as this one.
const BLACKLIST: [&str; 1] = ["text/x-tex"];

#[post("/", data = "<paste>")]
pub async fn upload(mut paste: Data<'_>) -> Result<String, &str> {
    let args = get_parsed_args();
    let limit = args.binary_upload_limit.mebibytes();
    let file_partial = paste.peek(limit.as_u64() as usize).await;
    let mime = tree_magic_mini::from_u8(file_partial);
    println!("{}", mime);

    if BLACKLIST.contains(&mime)
        || (!mime.contains("text") && !SUPPORTED_MIMETYPES.contains(&mime))
    {
        return Err("UNSUPPORTED_MIMETYPE");
    }

    let file = paste
        .open(limit)
        .into_bytes()
        .await
        .map_err(|_| "FILE_UPLOAD_FAILED")?;
    if !file.is_complete() {
        return Err("FILE_UPLOAD_FAILED");
    }

    let id = retention::save(args.upload, file.value)
        .await
        .map_err(|_| "FILE_UPLOAD_FAILED")?;
    Ok(format!("/p/{id}"))
}

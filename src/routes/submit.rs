use rocket::{form::Form, http::Status, response::Redirect};

use crate::{get_upload_dir, retention};

#[derive(FromForm)]
pub struct PasteIdForm {
    content: String,
    ext: String,
}

#[post("/submit", data = "<paste>")]
pub async fn submit(paste: Form<PasteIdForm>) -> Result<Redirect, Status> {
    let PasteIdForm { content, ext } = paste.into_inner();
    let id = retention::save(get_upload_dir(), content.into_bytes())
        .await
        .map_err(|_| Status::InternalServerError)?;
    Ok(Redirect::to(format!("/p/{id}.{ext}")))
}

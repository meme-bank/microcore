use chrono::{
  DateTime,
  Utc,
};
use membank_utils::uuid_v7::uuid_v7_with_utc_gen;
use serde::{
  Deserialize,
  Serialize,
};
use thiserror::Error;
use uuid::Uuid;

use crate::value::account_id::AccountId;

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum PhotoError
{
  #[error("Photo is uploaded at {uploaded_at}")]
  Uploaded
  {
    uploaded_at: DateTime<Utc>
  },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PhotoId(pub Uuid);

impl PhotoId
{
  pub fn to_url(&self, base_url: &str) -> String { format!("{}/{}.webp", base_url, self.0) }
}

impl From<PhotoId> for Uuid
{
  fn from(value: PhotoId) -> Self { value.0 }
}

impl From<Uuid> for PhotoId
{
  fn from(uuid: Uuid) -> Self { Self(uuid) }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum PhotoType
{
  Item,    // 512x512 (1/1)
  Avatar,  // 128x128 (1/1)
  Cover,   // 1280x512 (5/2)
  Icon,    // 64x64 (1/1)
  Unknown, // Any other size or type
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum UploadState
{
  Requested
  {
    requested_at: DateTime<Utc>
  },

  Uploaded
  {
    requested_at: DateTime<Utc>,
    uploaded_at: DateTime<Utc>,
    metadata: PhotoMetadata,
  },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PhotoMetadata
{
  pub width: i32,
  pub height: i32,
}

impl PhotoMetadata
{
  pub fn aspect_ratio(&self) -> f64
  {
    let width_f64: f64 = self.width.into();
    let height_f64: f64 = self.height.into();

    width_f64 / height_f64
  }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Photo
{
  pub id: PhotoId,
  pub owner_id: AccountId,
  pub photo_type: PhotoType,
  pub upload: UploadState,
}

impl Photo
{
  /// Запросить загрузку фото. Возвращает сущность с уникальным ID и типом, но без метаданных.
  pub fn request_upload(owner_id: AccountId, photo_type: PhotoType) -> Self
  {
    let uuid_with_utc = uuid_v7_with_utc_gen();

    Self { id: PhotoId(uuid_with_utc.0),
           owner_id,
           photo_type,
           upload: UploadState::Requested { requested_at: uuid_with_utc.1 } }
  }

  /// Завершить загрузку фото, заполнив метаданные.
  pub fn complete_upload(&mut self, metadata: PhotoMetadata) -> Result<(), PhotoError>
  {
    match self.upload
    {
      UploadState::Requested { requested_at } =>
      {
        self.upload = UploadState::Uploaded { requested_at,
                                              uploaded_at: Utc::now(),
                                              metadata };
        Ok(())
      }
      UploadState::Uploaded { uploaded_at, .. } => Err(PhotoError::Uploaded { uploaded_at }),
    }
  }
}

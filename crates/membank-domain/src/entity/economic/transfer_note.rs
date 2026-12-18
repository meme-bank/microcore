use chrono::{
  DateTime,
  Utc,
};
use membank_utils::uuid_v7::uuid_v7_with_utc_gen;
use rust_decimal::Decimal;
use serde::{
  Deserialize,
  Serialize,
};
use uuid::Uuid;

use crate::{
  entity::economic::wallet::WalletId,
  value::{
    account_id::AppClientId,
    money::Money,
  },
};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum TransferNoteType
{
  Personal,
  Buying,
  Tax,
  Emission,
  Subscription,
  PaymentIntent,
  DelegatedDebit,
  Royalty,
  Dividend,
  Interest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferNote
{
  pub id: Uuid,
  pub note_type: TransferNoteType,
  pub sender_id: WalletId,
  pub receiver_id: WalletId,
  pub amount: Money,
  pub exchange_rate_at_transfer: Decimal,
  pub initiated_by_app_id: Option<AppClientId>,
  pub reference_id: Option<Uuid>,
  pub noted_at: DateTime<Utc>,
  pub description: Option<String>,
}

impl TransferNote
{
  #[allow(clippy::too_many_arguments)]
  pub fn new(sender_id: WalletId,
             receiver_id: WalletId,
             amount: Money,
             current_rate: Decimal,
             note_type: TransferNoteType,
             initiated_by_app_id: Option<AppClientId>,
             reference_id: Option<Uuid>,
             description: Option<String>)
             -> Self
  {
    let uuid_with_utc = uuid_v7_with_utc_gen();

    Self { id: uuid_with_utc.0,
           note_type,
           sender_id,
           receiver_id,
           amount,
           exchange_rate_at_transfer: current_rate,
           initiated_by_app_id,
           reference_id,
           noted_at: uuid_with_utc.1,
           description }
  }
}

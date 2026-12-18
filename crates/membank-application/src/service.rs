pub mod crafting_service;
pub mod exchange_service;
pub mod finance_service;
pub mod payment_service;
pub mod tick_service;
pub mod trade_service;
pub mod transfer_service;

use std::collections::BTreeMap;

use membank_domain::entity::economic::wallet::{
  Wallet,
  WalletId,
};

use crate::{
  error::AppError,
  ports::TransactionContext,
};

/// Заблокировать набор кошельков в строго отсортированном порядке `WalletId ASC` (защита от deadlock).
pub(crate) async fn lock_wallets_sorted<Tx: TransactionContext>(
  tx: &mut Tx,
  ids: &[WalletId],
) -> Result<BTreeMap<WalletId, Wallet>, AppError>
{
  let mut sorted: Vec<WalletId> = ids.to_vec();
  sorted.sort();
  sorted.dedup();

  let locked = tx.get_wallets_for_update(&sorted).await?;
  let map: BTreeMap<WalletId, Wallet> = locked.into_iter().map(|w| (w.id, w)).collect();

  for id in &sorted
  {
    if !map.contains_key(id)
    {
      return Err(AppError::NotFound("wallet"));
    }
  }

  Ok(map)
}

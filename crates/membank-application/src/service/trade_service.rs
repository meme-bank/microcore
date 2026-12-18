use membank_domain::{
  entity::{
    economic::{
      hold::{
        Hold,
        HoldReason,
      },
      ledger::{
        LedgerEntry,
        LedgerTransaction,
        LedgerTransactionId,
        LedgerTransactionKind,
      },
      wallet::WalletId,
    },
    trading::{
      inventory_item::InventoryItem,
      resource_node::{
        ExtractionOutcome,
        ResourceNodeId,
      },
      service_contract::ServiceContractId,
    },
  },
  value::{
    account_id::AccountId,
    asset::AssetLot,
    money::Money,
    quantity::QuantityType,
    rate::BasisPoints,
  },
};
use rust_decimal::Decimal;

use crate::{
  error::AppError,
  events::{
    OutboxEvent,
    OutboxEventKind,
  },
  ports::{
    Clock,
    TransactionContext,
    UnitOfWork,
  },
  service::{
    lock_wallets_sorted,
    transfer_service::extract_currency_money,
  },
};

/// Сервис реального сектора торговли: добыча сырья (`ResourceNode`) и контракты на услуги
/// (`ServiceContract`) с эскроу и арбитражным разделом выплаты.
pub struct TradeService<U, C>
{
  uow: U,
  clock: C,
}

impl<U, C> TradeService<U, C>
  where U: UnitOfWork,
        C: Clock
{
  pub fn new(uow: U, clock: C) -> Self { Self { uow, clock } }

  /// Добыть базовое сырьё из месторождения `ResourceNode` (проверяет лицензию и месячную квоту,
  /// делит результат на долю добытчика и ренту государства, записывает `LedgerTransaction(Extraction)`).
  pub async fn extract_resource(&self,
                                node_id: ResourceNodeId,
                                actor_id: AccountId,
                                requested: Decimal)
                                -> Result<ExtractionOutcome, AppError>
  {
    let now = self.clock.now();
    let mut tx = self.uow.begin().await?;

    let mut node = tx.get_resource_node(node_id)
                     .await?
                     .ok_or(AppError::NotFound("resource node"))?;
    let blueprint = tx.get_blueprint(node.resource_blueprint_id)
                      .await?
                      .ok_or(AppError::NotFound("resource blueprint"))?;

    let outcome = node.extract(actor_id, requested, now)?;

    let total_qty = make_quantity_like(blueprint.base_measured, outcome.total_extracted)?;
    let producer_qty = make_quantity_like(blueprint.base_measured, outcome.producer_share)?;

    let mut entries = vec![LedgerEntry::debit(AccountId::SYSTEM,
                                              AssetLot::blueprint(node.resource_blueprint_id,
                                                                  total_qty)?)];

    if producer_qty.is_positive()
    {
      let mut producer_inv = match tx.get_inventory_item(actor_id, node.resource_blueprint_id)
                                     .await?
      {
        Some(existing) => existing,
        None =>
        {
          InventoryItem::new(node.resource_blueprint_id,
                             actor_id,
                             producer_qty.zero_like())?
        }
      };
      producer_inv.add(producer_qty)?;
      tx.save_inventory_item(&producer_inv).await?;
      entries.push(LedgerEntry::credit(actor_id,
                                       AssetLot::blueprint(node.resource_blueprint_id,
                                                           producer_qty)?));
    }

    if outcome.state_royalty_share > Decimal::ZERO
    {
      let royalty_qty = make_quantity_like(blueprint.base_measured, outcome.state_royalty_share)?;
      let mut state_inv = match tx.get_inventory_item(node.jurisdiction_state_id,
                                                      node.resource_blueprint_id)
                                  .await?
      {
        Some(existing) => existing,
        None =>
        {
          InventoryItem::new(node.resource_blueprint_id,
                             node.jurisdiction_state_id,
                             royalty_qty.zero_like())?
        }
      };
      state_inv.add(royalty_qty)?;
      tx.save_inventory_item(&state_inv).await?;
      entries.push(LedgerEntry::credit(node.jurisdiction_state_id,
                                       AssetLot::blueprint(node.resource_blueprint_id,
                                                           royalty_qty)?));
    }

    let ledger_tx = LedgerTransaction::new(LedgerTransactionKind::Extraction,
                                           entries,
                                           None,
                                           Some(node.id.0),
                                           Some("Resource extraction".into()))?;

    tx.save_resource_node(&node).await?;
    tx.append_ledger_tx(&ledger_tx).await?;
    tx.commit().await?;

    Ok(outcome)
  }

  /// Активировать контракт на услугу, заморозив вознаграждение заказчика в эскроу (`Hold`).
  pub async fn activate_service_contract(&self,
                                         contract_id: ServiceContractId,
                                         client_wallet_id: WalletId)
                                         -> Result<Hold, AppError>
  {
    let now = self.clock.now();
    let mut tx = self.uow.begin().await?;

    let mut contract = tx.get_service_contract(contract_id)
                         .await?
                         .ok_or(AppError::NotFound("service contract"))?;
    let reward_money = extract_currency_money(&contract.reward)?;

    let mut client_w = tx.get_wallet_for_update(client_wallet_id)
                         .await?
                         .ok_or(AppError::NotFound("client wallet"))?;
    if client_w.owner_id != contract.client_id
    {
      return Err(AppError::Unauthorized("wallet does not belong to contract client"));
    }

    let hold = Hold::new(contract.client_id,
                         contract.reward.clone(),
                         HoldReason::ServiceEscrow { contract_id: contract.id.0 },
                         None)?;
    contract.activate(hold.id, now)?;
    client_w.hold(&reward_money)?;

    tx.save_hold(&hold).await?;
    tx.save_service_contract(&contract).await?;
    tx.save_wallet(&client_w).await?;
    tx.commit().await?;

    Ok(hold)
  }

  /// Завершить спор по контракту на услугу вердиктом арбитра:
  /// делит замороженное эскроу между исполнителем (`contractor_payout_bps`) и возвратом заказчику.
  pub async fn resolve_service_dispute(&self,
                                       contract_id: ServiceContractId,
                                       arbiter_id: AccountId,
                                       contractor_payout_bps: BasisPoints,
                                       client_wallet_id: WalletId,
                                       contractor_wallet_id: WalletId)
                                       -> Result<Option<LedgerTransactionId>, AppError>
  {
    let now = self.clock.now();
    let mut tx = self.uow.begin().await?;

    let mut contract = tx.get_service_contract(contract_id)
                         .await?
                         .ok_or(AppError::NotFound("service contract"))?;
    let total_reward = extract_currency_money(&contract.reward)?;
    let escrow_hold_id = contract.resolve_dispute(arbiter_id, contractor_payout_bps, now)?;

    let mut hold = tx.get_hold(escrow_hold_id)
                     .await?
                     .ok_or(AppError::NotFound("service escrow hold"))?;
    let mut wallets =
      lock_wallets_sorted(&mut tx, &[client_wallet_id, contractor_wallet_id]).await?;
    let mut client_w = wallets.remove(&client_wallet_id)
                              .ok_or(AppError::NotFound("client wallet"))?;
    let mut contractor_w = wallets.remove(&contractor_wallet_id)
                                  .ok_or(AppError::NotFound("contractor wallet"))?;

    let contractor_amt = contractor_payout_bps.apply_to(total_reward.amount)?;
    let contractor_money = Money::new(contractor_amt, total_reward.currency_code.clone());
    let refund_money = total_reward.try_sub(&contractor_money)?;

    let ledger_tx_id = if contractor_money.is_positive()
    {
      hold.capture(contract.contractor_id, now)?;
      client_w.capture_hold(&contractor_money)?;
      contractor_w.deposit(&contractor_money)?;

      let ltx = LedgerTransaction::simple_transfer(LedgerTransactionKind::Transfer,
                                                   contract.client_id,
                                                   contract.contractor_id,
                                                   AssetLot::money(contractor_money)?,
                                                   None,
                                                   Some(contract.id.0),
                                                   Some("Service dispute payout".into()))?;
      let id = ltx.id;
      tx.append_ledger_tx(&ltx).await?;
      Some(id)
    }
    else
    {
      hold.release(now)?;
      None
    };

    if refund_money.is_positive()
    {
      client_w.release_hold(&refund_money)?;
    }

    tx.save_hold(&hold).await?;
    tx.save_service_contract(&contract).await?;
    tx.save_wallet(&client_w).await?;
    tx.save_wallet(&contractor_w).await?;
    tx.append_outbox_event(&OutboxEvent::new(OutboxEventKind::ServiceContractCompleted { contract_id:
                                                                                           contract.id,
                                                                                         client_id:
                                                                                           contract.client_id,
                                                                                         contractor_id:
                                                                                           contract
                                                                                             .contractor_id },
                                             None))
      .await?;

    tx.commit().await?;
    Ok(ledger_tx_id)
  }
}

fn make_quantity_like(template: QuantityType, value: Decimal) -> Result<QuantityType, AppError>
{
  match template
  {
    QuantityType::Pieces(_) =>
    {
      let int_val = i64::try_from(value.trunc())
        .map_err(|_| AppError::Validation("extracted pieces count overflow"))?;
      Ok(QuantityType::Pieces(int_val))
    }
    QuantityType::Weight(_) => Ok(QuantityType::Weight(value)),
    QuantityType::Volume(_) => Ok(QuantityType::Volume(value)),
  }
}

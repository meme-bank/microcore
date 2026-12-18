use membank_domain::{
  entity::{
    economic::{
      hold::{
        Hold,
        HoldId,
        HoldReason,
      },
      ledger::{
        LedgerEntry,
        LedgerTransaction,
        LedgerTransactionKind,
      },
      wallet::WalletId,
    },
    trading::{
      blueprint_item::BlueprintError,
      craft_job::{
        CraftJob,
        CraftJobId,
      },
      inventory_item::InventoryItem,
      item_instance::ItemInstance,
    },
  },
  value::{
    account_id::AccountId,
    asset::{
      AssetLot,
      BlueprintId,
      ItemInstanceId,
    },
    quantity::QuantityType,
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
  service::lock_wallets_sorted,
};

#[derive(Debug, Clone)]
pub struct StartCraftCommand
{
  pub producer_id: AccountId,
  pub blueprint_id: BlueprintId,
  pub batch_count: u32,
  pub station_instance_id: Option<ItemInstanceId>,
  /// Кошелёк производителя для удержания роялти (если рецепт защищён `Copyright` с `per_craft_fee`).
  pub producer_royalty_wallet_id: Option<WalletId>,
}

#[derive(Debug, Clone)]
pub struct CompleteCraftCommand
{
  pub job_id: CraftJobId,
  /// Кошельки для перечисления ранее замороженных роялти (если у `CraftJob` есть `royalty_due`).
  pub producer_royalty_wallet_id: Option<WalletId>,
  pub patent_owner_wallet_id: Option<WalletId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CraftCompletionResult
{
  pub job_id: CraftJobId,
  pub created_instances: Vec<ItemInstanceId>,
  pub stacked_quantity: Option<QuantityType>,
}

/// Сервис производства: запуск пакетного `CraftJob` и его завершение (`membank-worker` или `Lazy Claim`).
pub struct CraftingService<U, C>
{
  uow: U,
  clock: C,
}

impl<U, C> CraftingService<U, C>
  where U: UnitOfWork,
        C: Clock
{
  pub fn new(uow: U, clock: C) -> Self { Self { uow, clock } }

  /// Запустить пакетный крафт: списывает ингредиенты (`recipe * batch_count`), блокирует станок (`ItemInstance`),
  /// замораживает роялти на кошельке производителя и сохраняет `CraftJob`.
  pub async fn start_craft(&self, cmd: StartCraftCommand) -> Result<CraftJob, AppError>
  {
    let now = self.clock.now();
    let mut tx = self.uow.begin().await?;

    let blueprint = tx.get_blueprint(cmd.blueprint_id)
                      .await?
                      .ok_or(AppError::NotFound("blueprint"))?;
    let craft_info = blueprint.craft_info
                              .as_ref()
                              .ok_or(BlueprintError::NoRecipe)?
                              .clone();

    // 1. Загружаем станцию (если требуется) и создаём Hold
    let mut station_opt = match cmd.station_instance_id
    {
      Some(st_id) =>
      {
        let st = tx.get_item_instance(st_id)
                   .await?
                   .ok_or(AppError::NotFound("crafting station"))?;
        if st.owner_id != cmd.producer_id
        {
          return Err(AppError::Unauthorized("producer does not own crafting station"));
        }
        Some(st)
      }
      None => None,
    };

    let station_hold = match &station_opt
    {
      Some(st) =>
      {
        Some(Hold::new(cmd.producer_id,
                       AssetLot::item_instance(st.id),
                       HoldReason::TaxReserve,
                       None)?)
      }
      None => None,
    };
    let station_hold_id: Option<HoldId> = station_hold.as_ref().map(|h| h.id);

    // 2. Валидируем и запускаем CraftJob (проверит Copyright, прочность станка и заблокирует станок)
    let job = CraftJob::start(cmd.producer_id,
                              &blueprint,
                              cmd.batch_count,
                              station_opt.as_mut(),
                              station_hold_id,
                              now)?;

    // 3. Списываем все ингредиенты рецепта (`amount * batch_count`) в детерминированном порядке
    //    `blueprint_id ASC` для исключения deadlock при параллельных крафтах с пересекающимися рецептами
    let mut sorted_ingredients = craft_info.recipe.clone();
    sorted_ingredients.sort_by_key(|i| i.blueprint_id);

    let mut ledger_entries = Vec::new();
    for ingredient in &sorted_ingredients
    {
      let required = scale_quantity(ingredient.amount, cmd.batch_count)?;
      let mut inv = tx.get_inventory_item(cmd.producer_id, ingredient.blueprint_id)
                      .await?
                      .ok_or(AppError::NotFound("ingredient in inventory"))?;
      inv.consume(required)?;
      tx.save_inventory_item(&inv).await?;

      let lot = AssetLot::blueprint(ingredient.blueprint_id, required)?;
      ledger_entries.push(LedgerEntry::debit(cmd.producer_id, lot.clone()));
      ledger_entries.push(LedgerEntry::credit(AccountId::SYSTEM, lot));
    }

    // 4. Замораживаем роялти на кошельке производителя (если предусмотрены патентом)
    if let Some((_, royalty_money)) = &job.royalty_due
    {
      let wallet_id = cmd.producer_royalty_wallet_id
                         .ok_or(AppError::Validation("producer_royalty_wallet_id required for copyrighted recipe"))?;
      let mut wallet = tx.get_wallet_for_update(wallet_id)
                         .await?
                         .ok_or(AppError::NotFound("producer royalty wallet"))?;
      if wallet.owner_id != cmd.producer_id
      {
        return Err(AppError::Unauthorized("producer does not own royalty wallet"));
      }
      wallet.hold(royalty_money)?;
      tx.save_wallet(&wallet).await?;
    }

    if let Some(hold) = &station_hold
    {
      tx.save_hold(hold).await?;
    }
    if let Some(st) = &station_opt
    {
      tx.save_item_instance(st).await?;
    }
    if !ledger_entries.is_empty()
    {
      let consume_tx = LedgerTransaction::new(LedgerTransactionKind::CraftTransform,
                                              ledger_entries,
                                              None,
                                              Some(job.id.0),
                                              Some("Craft ingredients consumed".into()))?;
      tx.append_ledger_tx(&consume_tx).await?;
    }

    tx.save_craft_job(&job).await?;
    tx.commit().await?;
    Ok(job)
  }

  /// Завершить готовый `CraftJob` (вызывается как воркером `membank-worker`, так и игроком по `Lazy Claim`):
  /// разблокирует и изнашивает станок, выплачивает роялти владельцу патента, выдаёт результат и шлёт `OutboxEvent`.
  pub async fn complete_craft(&self,
                              cmd: CompleteCraftCommand)
                              -> Result<CraftCompletionResult, AppError>
  {
    let now = self.clock.now();
    let mut tx = self.uow.begin().await?;

    let mut job = tx.get_craft_job(cmd.job_id)
                    .await?
                    .ok_or(AppError::NotFound("craft job"))?;
    let blueprint = tx.get_blueprint(job.blueprint_id)
                      .await?
                      .ok_or(AppError::NotFound("blueprint"))?;

    let mut station_opt = match job.station_instance_id
    {
      Some(st_id) =>
      {
        Some(tx.get_item_instance(st_id)
               .await?
               .ok_or(AppError::NotFound("crafting station"))?)
      }
      None => None,
    };

    job.complete(station_opt.as_mut(), now)?;

    if let Some(st) = &station_opt
    {
      tx.save_item_instance(st).await?;
    }
    if let Some(hold_id) = job.station_hold_id
       && let Some(mut hold) = tx.get_hold(hold_id).await?
    {
      hold.release(now)?;
      tx.save_hold(&hold).await?;
    }

    // Выплачиваем ранее замороженные роялти владельцу патента
    if let Some((patent_owner, royalty_money)) = &job.royalty_due
    {
      let prod_wid =
        cmd.producer_royalty_wallet_id
           .ok_or(AppError::Validation("producer_royalty_wallet_id required to settle royalty"))?;
      let owner_wid =
        cmd.patent_owner_wallet_id
           .ok_or(AppError::Validation("patent_owner_wallet_id required to settle royalty"))?;

      let mut wallets = lock_wallets_sorted(&mut tx, &[prod_wid, owner_wid]).await?;
      let mut prod_w = wallets.remove(&prod_wid)
                              .ok_or(AppError::NotFound("producer wallet"))?;
      let mut owner_w = wallets.remove(&owner_wid)
                               .ok_or(AppError::NotFound("patent owner wallet"))?;

      if owner_w.owner_id != *patent_owner
      {
        return Err(AppError::Validation("patent_owner_wallet does not belong to copyright owner"));
      }

      prod_w.capture_hold(royalty_money)?;
      owner_w.deposit(royalty_money)?;

      let royalty_tx = LedgerTransaction::simple_transfer(LedgerTransactionKind::Royalty,
                                                          job.producer_id,
                                                          *patent_owner,
                                                          AssetLot::money(royalty_money.clone())?,
                                                          None,
                                                          Some(job.id.0),
                                                          Some("Craft copyright royalty".into()))?;

      tx.save_wallet(&prod_w).await?;
      tx.save_wallet(&owner_w).await?;
      tx.append_ledger_tx(&royalty_tx).await?;
    }

    // Выдаём результат крафта (уникальные экземпляры или пополнение стека)
    let mut created_instances = Vec::new();
    let mut stacked_quantity = None;
    let mut output_entries = Vec::new();

    if blueprint.spawns_unique_instance()
    {
      let max_health = blueprint.station_properties
                                .as_ref()
                                .map_or(100, |s| s.max_health);
      for _ in 0..job.batch_count
      {
        let instance = ItemInstance::new(blueprint.id,
                                         job.producer_id,
                                         job.producer_id,
                                         max_health,
                                         None)?;
        let lot = AssetLot::item_instance(instance.id);
        output_entries.push(LedgerEntry::debit(AccountId::SYSTEM, lot.clone()));
        output_entries.push(LedgerEntry::credit(job.producer_id, lot));
        created_instances.push(instance.id);
        tx.save_item_instance(&instance).await?;
      }
    }
    else
    {
      let produced = scale_quantity(blueprint.base_measured, job.batch_count)?;
      let mut inv = match tx.get_inventory_item(job.producer_id, blueprint.id).await?
      {
        Some(existing) => existing,
        None => InventoryItem::new(blueprint.id, job.producer_id, produced.zero_like())?,
      };
      inv.add(produced)?;
      tx.save_inventory_item(&inv).await?;

      let lot = AssetLot::blueprint(blueprint.id, produced)?;
      output_entries.push(LedgerEntry::debit(AccountId::SYSTEM, lot.clone()));
      output_entries.push(LedgerEntry::credit(job.producer_id, lot));
      stacked_quantity = Some(produced);
    }

    let output_tx = LedgerTransaction::new(LedgerTransactionKind::CraftTransform,
                                           output_entries,
                                           None,
                                           Some(job.id.0),
                                           Some("Craft output produced".into()))?;
    tx.append_ledger_tx(&output_tx).await?;
    tx.save_craft_job(&job).await?;
    tx.append_outbox_event(&OutboxEvent::new(OutboxEventKind::CraftJobCompleted { job_id: job.id,
                                                                                  producer_id:
                                                                                    job.producer_id,
                                                                                  blueprint_id:
                                                                                    job.blueprint_id,
                                                                                  batch_count:
                                                                                    job.batch_count },
                                             None))
      .await?;

    tx.commit().await?;

    Ok(CraftCompletionResult { job_id: job.id,
                               created_instances,
                               stacked_quantity })
  }
}

fn scale_quantity(base: QuantityType, batch_count: u32) -> Result<QuantityType, AppError>
{
  let factor_dec = Decimal::from(batch_count);
  let factor_i64 = i64::from(batch_count);
  match base
  {
    QuantityType::Pieces(v) =>
    {
      v.checked_mul(factor_i64)
       .map(QuantityType::Pieces)
       .ok_or(AppError::Validation("quantity overflow"))
    }
    QuantityType::Weight(v) =>
    {
      v.checked_mul(factor_dec)
       .map(QuantityType::Weight)
       .ok_or(AppError::Validation("quantity overflow"))
    }
    QuantityType::Volume(v) =>
    {
      v.checked_mul(factor_dec)
       .map(QuantityType::Volume)
       .ok_or(AppError::Validation("quantity overflow"))
    }
  }
}

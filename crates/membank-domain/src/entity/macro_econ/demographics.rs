use rust_decimal::{
  Decimal,
  RoundingStrategy,
};
use serde::{
  Deserialize,
  Serialize,
};
use thiserror::Error;

use crate::value::{
  account_id::AccountId,
  asset::BlueprintId,
};

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum DemographicsError
{
  #[error("Wellbeing must be within [0, 100]")]
  InvalidWellbeing,
  #[error("Fulfillment ratio must be within [0, 1]")]
  InvalidFulfillmentRatio,
}

/// Норматив потребления товара для содержания населения государства за 1 игровой год (12 дней).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpkeepRequirement
{
  pub blueprint_id: BlueprintId,
  /// Сколько единиц товара требуется на каждую `1000` населения за игровой год.
  pub units_per_thousand_pop: Decimal,
}

/// Опциональный модуль РП-демографии государства (включается через `Setting`).
/// Не создаёт NPC-денег из воздуха: работает как драйвер госзаказа (сток товаров игроков)
/// и масштабирует квоты добычи базового сырья (`ResourceNode`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateDemographics
{
  pub state_id: AccountId,
  pub population: u64,
  /// Индекс благосостояния (`0.0..=100.0`).
  pub wellbeing: Decimal,
  pub upkeep_basket: Vec<UpkeepRequirement>,
}

impl StateDemographics
{
  pub fn new(state_id: AccountId,
             population: u64,
             wellbeing: Decimal,
             upkeep_basket: Vec<UpkeepRequirement>)
             -> Result<Self, DemographicsError>
  {
    if wellbeing < Decimal::ZERO || wellbeing > Decimal::from(100)
    {
      return Err(DemographicsError::InvalidWellbeing);
    }

    Ok(Self { state_id,
              population,
              wellbeing,
              upkeep_basket })
  }

  /// Рассчитать необходимый объём закупок потребительских товаров на игровой год (12 дней).
  pub fn required_yearly_upkeep(&self) -> Vec<(BlueprintId, Decimal)>
  {
    let pop_thousands = Decimal::from(self.population) / Decimal::from(1000);
    self.upkeep_basket
        .iter()
        .map(|req| {
          let qty = (req.units_per_thousand_pop * pop_thousands)
            .round_dp_with_strategy(4, RoundingStrategy::MidpointAwayFromZero);
          (req.blueprint_id, qty)
        })
        .collect()
  }

  /// Множитель для `ResourceNode::reset_monthly_quota`:
  /// при `population = 10_000` и `wellbeing = 50` равен `1.0`, растёт с населением и благосостоянием.
  pub fn extraction_quota_multiplier(&self) -> Decimal
  {
    let pop_factor = Decimal::from(self.population) / Decimal::from(10_000);
    let wellbeing_factor = Decimal::new(5, 1) + (self.wellbeing / Decimal::from(100)); // 0.5 .. 1.5
    (pop_factor * wellbeing_factor).max(Decimal::new(1, 1)) // минимум 0.1x, чтобы добыча не обнулялась
                                   .round_dp_with_strategy(4, RoundingStrategy::ToZero)
  }

  /// Применить итог годового снабжения населения (`fulfillment_ratio` в `[0.0, 1.0]`):
  /// - `>= 0.8` -> `wellbeing` и `population` растут;
  /// - `< 0.5` -> `wellbeing` и `population` снижаются (сокращая квоты добычи).
  pub fn apply_yearly_upkeep_result(&mut self,
                                    fulfillment_ratio: Decimal)
                                    -> Result<(), DemographicsError>
  {
    if fulfillment_ratio < Decimal::ZERO || fulfillment_ratio > Decimal::ONE
    {
      return Err(DemographicsError::InvalidFulfillmentRatio);
    }

    let high = Decimal::new(8, 1); // 0.8
    let low = Decimal::new(5, 1); // 0.5

    if fulfillment_ratio >= high
    {
      self.wellbeing = (self.wellbeing + Decimal::from(5)).min(Decimal::from(100));
      let growth = (self.population / 50).max(1); // +2% в игровой год
      self.population = self.population.saturating_add(growth);
    }
    else if fulfillment_ratio < low
    {
      self.wellbeing = (self.wellbeing - Decimal::from(10)).max(Decimal::ZERO);
      let decline = self.population / 33; // ~-3% в игровой год
      self.population = self.population.saturating_sub(decline);
    }

    Ok(())
  }
}

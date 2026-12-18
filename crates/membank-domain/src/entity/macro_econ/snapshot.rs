use chrono::{
  DateTime,
  Utc,
};
use rust_decimal::{
  Decimal,
  RoundingStrategy,
};
use serde::{
  Deserialize,
  Serialize,
};

use crate::value::account_id::AccountId;

/// Область расчёта макроэкономического среза.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MacroScope
{
  World,
  State(AccountId),
  Union(AccountId),
}

/// Наблюдаемый макроэкономический срез за игровой месяц (`1 реальный день`).
/// Вычисляется строго из реальных сделок и балансов без NPC-симуляции.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacroSnapshot
{
  pub game_month_id: u64,
  pub scope: MacroScope,
  /// ВВП (подтверждённый оборот конечных товаров и услуг) в `MLC`.
  pub gdp_mlc: Decimal,
  /// Индекс потребительских цен (`100.0` = базовый период).
  pub cpi_index: Decimal,
  /// Инфляция год-к-году (за последние 12 игровых месяцев) в долях (`0.05` = 5%).
  pub inflation_yoy_ratio: Decimal,
  /// Свободные средства на кошельках (`available`).
  pub m0_mlc: Decimal,
  /// `M0` + `held` + депозиты до востребования.
  pub m1_mlc: Decimal,
  /// `M1` + срочные депозиты.
  pub m2_mlc: Decimal,
  /// Скорость обращения денег (`GDP / M1`).
  pub money_velocity: Decimal,
  pub exports_mlc: Decimal,
  pub imports_mlc: Decimal,
  /// Коэффициент Джини распределения капитала (`0.0` = абсолютное равенство, `1.0` = макс. неравенство).
  pub gini_coefficient: Decimal,
  pub recorded_at: DateTime<Utc>,
}

impl MacroSnapshot
{
  /// Торговый баланс (`exports - imports`).
  pub fn trade_balance_mlc(&self) -> Decimal { self.exports_mlc - self.imports_mlc }

  /// Скорость обращения денег `V = GDP / M1` (возвращает `0`, если `M1 <= 0`).
  pub fn calculate_money_velocity(gdp_mlc: Decimal, m1_mlc: Decimal) -> Decimal
  {
    if m1_mlc <= Decimal::ZERO || gdp_mlc <= Decimal::ZERO
    {
      return Decimal::ZERO;
    }
    (gdp_mlc / m1_mlc).round_dp_with_strategy(6, RoundingStrategy::MidpointAwayFromZero)
  }

  /// Вычислить коэффициент Джини по набору неотрицательных балансов игроков:
  /// `G = (2 * sum(i * x_i)) / (n * sum(x_i)) - (n + 1) / n`, где `x` отсортированы по возрастанию (`i = 1..=n`).
  pub fn calculate_gini(balances: &[Decimal]) -> Decimal
  {
    let mut sorted: Vec<Decimal> = balances.iter()
                                           .copied()
                                           .filter(|b| *b >= Decimal::ZERO)
                                           .collect();
    let n = sorted.len();
    if n <= 1
    {
      return Decimal::ZERO;
    }

    sorted.sort();
    let total: Decimal = sorted.iter().copied().sum();
    if total.is_zero()
    {
      return Decimal::ZERO;
    }

    let mut weighted_sum = Decimal::ZERO;
    for (idx, val) in sorted.iter().enumerate()
    {
      let rank = Decimal::from((idx + 1) as u64);
      weighted_sum += rank * *val;
    }

    let n_dec = Decimal::from(n as u64);
    let term1 = (Decimal::from(2) * weighted_sum) / (n_dec * total);
    let term2 = (n_dec + Decimal::ONE) / n_dec;
    (term1 - term2).clamp(Decimal::ZERO, Decimal::ONE)
                   .round_dp_with_strategy(6, RoundingStrategy::MidpointAwayFromZero)
  }
}

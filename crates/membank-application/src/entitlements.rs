use std::collections::BTreeSet;

use serde::{
  Deserialize,
  Serialize,
};

/// Уровень реальной подписки поддержки проекта (приходит в JWT claims с Auth-сервера).
/// Строго отделён от внутриигровой `trading::Subscription` и не даёт Pay-to-Win преимуществ в экономике.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SubscriptionTier
{
  #[default]
  Free,
  Supporter,
  Developer,
}

/// Неигровые флаги удобства, косметики, аналитики и квот API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Entitlement
{
  BetaAccess,
  CustomWalletThemes,
  AnalyticsExport,
  PriceAndRiskAlerts,
  ExtendedWalletSlots,
  HighApiRateLimit,
  ExtendedWebhookLogs,
}

/// Набор прав аккаунта, извлечённый из JWT Auth-сервера.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountEntitlements
{
  pub tier: SubscriptionTier,
  pub flags: BTreeSet<Entitlement>,
}

impl Default for AccountEntitlements
{
  fn default() -> Self { Self::free() }
}

impl AccountEntitlements
{
  pub fn free() -> Self
  {
    Self { tier: SubscriptionTier::Free,
           flags: BTreeSet::new() }
  }

  pub fn supporter() -> Self
  {
    Self { tier: SubscriptionTier::Supporter,
           flags: [Entitlement::BetaAccess,
                   Entitlement::CustomWalletThemes,
                   Entitlement::AnalyticsExport,
                   Entitlement::PriceAndRiskAlerts,
                   Entitlement::ExtendedWalletSlots].into_iter()
                                                    .collect() }
  }

  pub fn developer() -> Self
  {
    let mut ent = Self::supporter();
    ent.tier = SubscriptionTier::Developer;
    ent.flags.insert(Entitlement::HighApiRateLimit);
    ent.flags.insert(Entitlement::ExtendedWebhookLogs);
    ent
  }

  pub fn has(&self, entitlement: Entitlement) -> bool { self.flags.contains(&entitlement) }

  /// Удобный лимит кошельков / «конвертов» на одного гражданина.
  pub fn max_wallets(&self) -> usize
  {
    if self.has(Entitlement::ExtendedWalletSlots)
    {
      30
    }
    else
    {
      5
    }
  }

  /// Лимит запросов стороннего API в минуту.
  pub fn api_rate_limit_per_min(&self) -> u32
  {
    if self.has(Entitlement::HighApiRateLimit)
    {
      300
    }
    else
    {
      60
    }
  }

  /// Глубина хранения логов доставок вебхуков (в днях).
  pub fn webhook_log_retention_days(&self) -> u32
  {
    if self.has(Entitlement::ExtendedWebhookLogs)
    {
      30
    }
    else
    {
      3
    }
  }
}

#[cfg(test)]
mod tests
{
  use super::*;

  #[test]
  fn entitlements_scale_qol_and_api_quotas_without_affecting_economy()
  {
    let free = AccountEntitlements::free();
    assert!(!free.has(Entitlement::BetaAccess));
    assert_eq!(free.max_wallets(), 5);
    assert_eq!(free.api_rate_limit_per_min(), 60);
    assert_eq!(free.webhook_log_retention_days(), 3);

    let sup = AccountEntitlements::supporter();
    assert!(sup.has(Entitlement::BetaAccess));
    assert!(sup.has(Entitlement::AnalyticsExport));
    assert_eq!(sup.max_wallets(), 30);
    assert_eq!(sup.api_rate_limit_per_min(), 60);

    let dev = AccountEntitlements::developer();
    assert_eq!(dev.api_rate_limit_per_min(), 300);
    assert_eq!(dev.webhook_log_retention_days(), 30);
  }
}

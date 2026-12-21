//! Query response types for pool_v2 contract queries.
//!
//! We do not JSON-serialize storage models (e.g. ReserveStateV1) directly. Response types
//! include derived fields (total_liquidity, total_borrow) so clients get a complete view.

use crate::model::directed_sale::DirectedSaleOfferV1;
use crate::model::health::BorrowerHealthResponseV1;
use crate::model::{error::ContractError, Denom, ReserveStateV1};
use cosmwasm_std::{Timestamp, Uint128};
use result_extensions::ResultExtensions;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::convert::TryFrom;
use std::str::FromStr;

/// Per-asset amount in GetCollateralRequirements, GetBorrowerPosition, and GetState.
/// The shared type is intentional; splitting it would be a breaking API change.
///
/// `satisfiable` is whether this row is a usable figure:
/// - GetCollateralRequirements: `true` if `amount` is a real quote (including 0 additional
///   needed); `false` if a positive requirement could not be quoted (missing/stale/zero
///   price, zero haircut, or units that do not fit `u128`). The flag is deliberately coarse:
///   it does not distinguish a transient down feed from a permanent condition (zero haircut
///   or unrepresentable units).
/// - GetBorrowerPosition: `true` if this holding was priced into USD/LTV.
/// - GetState: always `true` (pool holdings, not a quote).
///
/// Defaults to `true` so older JSON that omits the field is treated as a real figure.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
pub struct AssetRequirementV1 {
    pub asset_id: String,
    pub amount: Uint128,
    #[serde(default = "default_true")]
    pub satisfiable: bool,
}

fn default_true() -> bool {
    true
}

impl AssetRequirementV1 {
    pub fn holding(asset_id: impl Into<String>, amount: Uint128, satisfiable: bool) -> Self {
        Self {
            asset_id: asset_id.into(),
            amount,
            satisfiable,
        }
    }

    pub fn quoted(asset_id: impl Into<String>, amount: Uint128) -> Self {
        Self::holding(asset_id, amount, true)
    }

    pub fn unquotable(asset_id: impl Into<String>) -> Self {
        Self::holding(asset_id, Uint128::zero(), false)
    }
}

/// Reserve as returned in GetState / GetReserve: stored fields plus derived totals (strings for JSON).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
pub struct ReserveStateResponseV1 {
    pub liquidity_index: String,
    pub borrow_index: String,
    pub last_updated_at: Timestamp,
    pub total_scaled_liquidity: String,
    pub total_scaled_borrow: String,
    pub accrued_reserve: String,
    /// Bad debt shortfall in lending base units (see liquidation bad-debt path).
    pub deficit_underlying: String,
    /// Total supplied (underlying): total_scaled_liquidity × liquidity_index.
    pub total_liquidity: String,
    /// Total borrowed (underlying): total_scaled_borrow × borrow_index.
    pub total_borrow: String,
}

impl TryFrom<ReserveStateV1> for ReserveStateResponseV1 {
    type Error = ContractError;

    fn try_from(r: ReserveStateV1) -> Result<Self, Self::Error> {
        let total_liquidity = r.total_liquidity()?;
        let total_borrow = r.total_borrow()?;
        Self {
            liquidity_index: r.liquidity_index.to_string(),
            borrow_index: r.borrow_index.to_string(),
            last_updated_at: r.last_updated_at,
            total_scaled_liquidity: r.total_scaled_liquidity.to_string(),
            total_scaled_borrow: r.total_scaled_borrow.to_string(),
            accrued_reserve: r.accrued_reserve.to_string(),
            deficit_underlying: r.deficit_underlying.to_string(),
            total_liquidity: total_liquidity.to_string(),
            total_borrow: total_borrow.to_string(),
        }
        .to_ok()
    }
}

impl From<ReserveStateResponseV1> for ReserveStateV1 {
    fn from(r: ReserveStateResponseV1) -> Self {
        use cosmwasm_std::Decimal256;
        Self {
            liquidity_index: Decimal256::from_str(&r.liquidity_index).unwrap_or(Decimal256::zero()),
            borrow_index: Decimal256::from_str(&r.borrow_index).unwrap_or(Decimal256::zero()),
            last_updated_at: r.last_updated_at,
            total_scaled_liquidity: r.total_scaled_liquidity.parse().unwrap_or(0),
            total_scaled_borrow: r.total_scaled_borrow.parse().unwrap_or(0),
            accrued_reserve: r.accrued_reserve.parse().unwrap_or(0),
            deficit_underlying: r.deficit_underlying.parse().unwrap_or(0),
        }
    }
}

/// Response for the GetReserve query.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
pub struct ReserveResponseV1 {
    /// Effective reserve (indexes accrued to current block) with total_liquidity / total_borrow.
    pub reserve: ReserveStateResponseV1,
    /// Current borrower APR (from utilization), clamped at `max_rate`.
    pub current_borrower_rate: String,
    /// Current lender APR (from utilization). Not bounded by `max_rate`; when `u > 1` this can
    /// exceed `borrower_rate * (1 - reserve_factor)` because it is a rate against `total_liquidity`.
    pub current_lender_rate: String,
    /// Utilization (total_borrow / total_liquidity).
    pub utilization: String,
}

/// Response for the GetBorrowerPosition query: debt plus collateral amounts, value (USD), LTV, and health.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
pub struct BorrowerPositionResponseV1 {
    pub address: String,
    pub scaled_borrow: String,
    pub underlying_debt: String,
    pub underlying_debt_display: String,
    pub lending_denom: Denom,
    /// Collateral amounts per asset (base units). Held denoms are always listed, including
    /// those omitted from [`Self::collateral_value_usd`] (`satisfiable` is false on those).
    pub collateral: Vec<AssetRequirementV1>,
    /// Held collateral denoms omitted from [`Self::collateral_value_usd`] because the stored
    /// oracle price is missing, zero, or stale. Empty when every held asset was priced.
    /// Does not affect `health` (that still uses the remaining priced collateral).
    #[serde(default)]
    pub unpriceable_collateral: Vec<String>,
    /// Total collateral value in USD (after haircuts). "0" if no collateral or oracle unavailable.
    pub collateral_value_usd: String,
    /// Loan-to-value (debt value / collateral value). "0" if no collateral, or when
    /// [`Self::health`] is `"unknown"` because the lending-denom price is stale.
    /// Uses fresh oracle prices (same bound as Borrow): stale collateral is omitted.
    pub loan_to_value: String,
    /// Health state (serializes as "healthy" | "unhealthy" | "liquidatable" | "no_collateral" | "unknown").
    /// Uses the same fresh-price LTV as [`Self::loan_to_value`].
    pub health: BorrowerHealthResponseV1,
    /// When `health` is `"unknown"` because the lending-denom borrow-side price is stale,
    /// names that denom. While the lending price is stale for borrow-side valuation but still
    /// within `max_liquidation_staleness_seconds` for liquidation, `health` is `"unknown"` with
    /// this field set and [`Self::liquidation_health`] may still be computed. Once the lending
    /// price is also past `max_liquidation_staleness_seconds`, both `health` and
    /// [`Self::liquidation_health`] are `"unknown"` and this field remains set. Other unknown
    /// reasons (e.g. arithmetic limits) may also appear here.
    pub health_unknown_reason: Option<String>,
    /// Loan-to-value using last-known prices within `max_liquidation_staleness_seconds`
    /// (same bound as Liquidate). "0" if no collateral, or when [`Self::liquidation_health`]
    /// is `"unknown"` because the lending-denom price is past that bound.
    pub liquidation_ltv: String,
    /// Health from [`Self::liquidation_ltv`] (same last-known bound as Liquidate).
    pub liquidation_health: BorrowerHealthResponseV1,
    /// Held collateral denoms omitted from liquidation LTV (missing, zero, or last-known
    /// older than `max_liquidation_staleness_seconds`). Not seizable in a partial liquidation;
    /// swept on a write-off. Empty when every held asset is within the last-known bound.
    #[serde(default)]
    pub liquidation_unpriceable_collateral: Vec<String>,
    /// The borrower's directed-sale offer, including an expired one, which stays visible until
    /// cleared by `Borrow`, `Repay`, or `Liquidate`, or replaced by an `AdjustDirectedCollateralSale`
    /// increase. `None` when never set, cancelled, fully filled, deleted by a closed loan (full
    /// repay or write-off), deleted by `Borrow` from zero debt, deleted on expiry
    /// (`Borrow`/`Repay`/`Liquidate`), or shrunk to empty by a `Borrow`, `Repay`, or `Liquidate`
    /// re-fit, or shrunk to empty by an `AdjustDirectedCollateralSale` decrease.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directed_sale_offer: Option<DirectedSaleOfferV1>,
    /// Directed-sale mutate nonce. `0` if this borrower has never set, adjusted, or cancelled.
    /// Survives fill and cancel. The next `AdjustDirectedCollateralSale` must use this value plus one.
    #[serde(default)]
    pub directed_sale_version: u64,
}

/// Response for the GetCollateralRequirements query.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
pub struct CollateralRequirementsResponseV1 {
    /// Required total collateral value in USD (after haircuts) so LTV <= margin_rate (Healthy; covers existing + new debt).
    pub required_collateral_value_usd: String,
    /// Additional collateral value in USD the user must add. Equals required total when no borrower; when borrower is set, total minus their existing collateral. Use this to combine assets (any mix whose haircutted value ≥ this).
    pub additional_collateral_value_usd: String,
    /// Per-asset minimum amount. When borrower is set these are *additional* amounts needed; otherwise the amount of each asset that would satisfy the full requirement alone.
    /// `satisfiable` is false when a positive requirement could not be quoted. The flag is
    /// deliberately coarse (down feed vs zero haircut vs unrepresentable units).
    pub required: Vec<AssetRequirementV1>,
    /// Held collateral denoms omitted from the existing-collateral credit that reduces
    /// [`Self::additional_collateral_value_usd`] because the stored oracle price is missing,
    /// zero, or stale. Empty when `borrower` is unset or every held asset was priced.
    /// Those denoms may be absent from [`Self::required`] when they were not requested.
    #[serde(default)]
    pub unpriceable_collateral: Vec<String>,
}

/// Response for the GetBorrowerStatus query.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
pub struct BorrowerStatusResponseV1 {
    /// When true, this borrower is marked require-commit.
    pub require_commit: bool,
}

/// Response for the GetLenderStatus query. Supply balance comes from repo_token_cw20 Balance (and TokenInfo) query.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
pub struct LenderStatusResponseV1 {
    /// When true, this lender must pass commit_funds: true in Withdraw/WithdrawExact payloads to withdraw.
    pub require_commit_on_exit: bool,
}

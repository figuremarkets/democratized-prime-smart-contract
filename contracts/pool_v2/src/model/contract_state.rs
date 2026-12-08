use std::collections::HashSet;

use cosmwasm_std::{ensure, Addr, Api, Decimal256, Uint128};
use schemars::JsonSchema;
use serde::de::Error as DeError;
use serde::{Deserialize, Deserializer, Serialize};

use crate::model::collateral::CollateralAssetV1;
use crate::model::error::{illegal_argument, illegal_state, ContractError};
use crate::model::{Denom, RateParamsV1};

/// Default outer bound on last-known oracle prices used for liquidation (1 hour).
/// Long enough to ride out an ordinary oracle interruption (~120× a 30s heartbeat);
/// short enough that a frozen feed cannot be farmed. `0` means any expired price
/// is unpriceable (last-known disabled).
///
/// Borrow / RemoveCollateral still require a **fresh** lending-denom price and give no
/// credit for stale collateral (oracle staleness threshold, typically tens of seconds).
/// Liquidation may use last-known prices up to this bound. Owner-only may raise it up to
/// [`MAX_ALLOWED_LIQUIDATION_STALENESS_SECONDS`]; permissionless is capped at
/// [`MAX_PERMISSIONLESS_LIQUIDATION_STALENESS_SECONDS`].
pub const DEFAULT_MAX_LIQUIDATION_STALENESS_SECONDS: u64 = 60 * 60;

/// Hard cap so a custodian cannot restore last-known prices into "this quote is
/// meaningless" territory. Applies only under [`LiquidationAccess::LiquidatorOnly`].
pub const MAX_ALLOWED_LIQUIDATION_STALENESS_SECONDS: u64 = 24 * 60 * 60;

/// Last-known window allowed with [`LiquidationAccess::Permissionless`]. Same as the
/// default: at 50% annual vol, ~1h drift stays inside a 2% bonus; 24h does not.
pub const MAX_PERMISSIONLESS_LIQUIDATION_STALENESS_SECONDS: u64 =
    DEFAULT_MAX_LIQUIDATION_STALENESS_SECONDS;

/// Maximum number of addresses in [`ContractStateV1::liquidators`].
pub const MAX_LIQUIDATORS: usize = 10;

/// Validate and canonicalize a liquidator list: trim each entry, reject an empty list,
/// more than [`MAX_LIQUIDATORS`] addresses, blanks, invalid addresses, and duplicates.
/// The returned vec keeps the submitted order.
pub fn validate_liquidator_list(
    api: &dyn Api,
    addresses: &[String],
) -> Result<Vec<Addr>, ContractError> {
    ensure!(
        !addresses.is_empty(),
        illegal_argument("liquidators cannot be empty")
    );
    ensure!(
        addresses.len() <= MAX_LIQUIDATORS,
        illegal_argument(format!(
            "no more than {MAX_LIQUIDATORS} liquidators allowed"
        ))
    );
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(addresses.len());
    for raw in addresses {
        let trimmed = raw.trim();
        ensure!(
            !trimmed.is_empty(),
            illegal_argument("liquidator address cannot be empty")
        );
        let addr = api
            .addr_validate(trimmed)
            .map_err(|err| illegal_argument(err.to_string()))?;
        ensure!(
            seen.insert(addr.clone()),
            illegal_argument("duplicate liquidator")
        );
        out.push(addr);
    }
    Ok(out)
}

const _: () =
    assert!(DEFAULT_MAX_LIQUIDATION_STALENESS_SECONDS <= MAX_ALLOWED_LIQUIDATION_STALENESS_SECONDS);
const _: () = assert!(
    MAX_PERMISSIONLESS_LIQUIDATION_STALENESS_SECONDS <= MAX_ALLOWED_LIQUIDATION_STALENESS_SECONDS
);

/// Reject permissionless liquidation unless last-known, bad-debt allocation, and deficit
/// are compatible. Call after applying config so either field-order is caught.
pub fn ensure_permissionless_config(
    access: LiquidationAccess,
    max_liquidation_staleness_seconds: u64,
    allocation: BadDebtLossAllocation,
    deficit_underlying: u128,
) -> Result<(), ContractError> {
    if access == LiquidationAccess::Permissionless {
        ensure!(
            max_liquidation_staleness_seconds <= MAX_PERMISSIONLESS_LIQUIDATION_STALENESS_SECONDS,
            illegal_argument(
                "max_liquidation_staleness_seconds too high for permissionless liquidation"
            )
        );
        ensure!(
            allocation == BadDebtLossAllocation::ImmediateLiquidityIndexHaircut,
            illegal_argument(
                "permissionless liquidation requires immediate_liquidity_index_haircut"
            )
        );
        ensure!(
            deficit_underlying == 0,
            illegal_argument(
                "cannot enable permissionless liquidation while deficit_underlying > 0; \
                 clear the deficit with EliminateDeficit or SocializeDeficit first"
            )
        );
    }
    Ok(())
}

pub fn default_max_liquidation_staleness_seconds() -> u64 {
    DEFAULT_MAX_LIQUIDATION_STALENESS_SECONDS
}

/// How bad-debt liquidation (residual scaled debt after collateral exhausted) hits suppliers.
/// [`Self::DeferredToDeficit`] is backstop/cover-from-outside (owner-controlled trigger).
/// [`Self::ImmediateLiquidityIndexHaircut`] socializes in the liquidating tx (required for
/// [`LiquidationAccess::Permissionless`]).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum BadDebtLossAllocation {
    /// Book `deficit_underlying`; reduce via **EliminateDeficit** or **SocializeDeficit**
    /// (pro-rata `liquidity_index` haircut + lower deficit).
    #[default]
    DeferredToDeficit,
    /// In the same liquidation tx, apply a pro-rata `liquidity_index` haircut for the bad-debt amount
    /// (no `deficit_underlying` increment for that slice).
    ImmediateLiquidityIndexHaircut,
}

/// Who may call [`crate::msg::ExecuteMsg::Liquidate`]. Default remains liquidator-only.
/// [`Self::Permissionless`] requires last-known ≤ [`MAX_PERMISSIONLESS_LIQUIDATION_STALENESS_SECONDS`],
/// [`BadDebtLossAllocation::ImmediateLiquidityIndexHaircut`], and `deficit_underlying == 0`
/// (see [`ensure_permissionless_config`]). Unpriceable collateral that is load-bearing
/// (counting last-known of dropped feeds would make the position not liquidatable, or a
/// dropped feed has no stored quote) still requires the owner. Paused still
/// blocks Liquidate for everyone.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum LiquidationAccess {
    /// Only an address in the liquidator list may liquidate.
    #[default]
    LiquidatorOnly,
    /// Any address may liquidate a fully-quoted liquidatable borrower.
    /// Unpriceable collateral that is load-bearing still requires the owner.
    Permissionless,
}

impl LiquidationAccess {
    pub fn as_str(self) -> &'static str {
        match self {
            LiquidationAccess::LiquidatorOnly => "liquidator_only",
            LiquidationAccess::Permissionless => "permissionless",
        }
    }
}

/// Parse persisted [`ContractStateV1::liquidation_access`] (`la`). Legacy pools stored
/// `owner_only` before the liquidator role was split out; that tag maps to
/// [`LiquidationAccess::LiquidatorOnly`]. Execute/instantiate JSON does not use this helper.
fn liquidation_access_from_storage_str(s: &str) -> Result<LiquidationAccess, String> {
    match s {
        "liquidator_only" | "owner_only" => Ok(LiquidationAccess::LiquidatorOnly),
        "permissionless" => Ok(LiquidationAccess::Permissionless),
        other => Err(format!(
            "unknown variant `{other}`, expected `liquidator_only`, `owner_only`, or `permissionless`"
        )),
    }
}

fn deserialize_liquidation_access_from_storage<'de, D>(
    deserializer: D,
) -> Result<LiquidationAccess, D::Error>
where
    D: Deserializer<'de>,
{
    let s = String::deserialize(deserializer)?;
    liquidation_access_from_storage_str(&s).map_err(DeError::custom)
}

impl BadDebtLossAllocation {
    /// Stable snake_case tag for event attributes (matches JSON).
    pub fn as_str(self) -> &'static str {
        match self {
            BadDebtLossAllocation::DeferredToDeficit => "deferred_to_deficit",
            BadDebtLossAllocation::ImmediateLiquidityIndexHaircut => {
                "immediate_liquidity_index_haircut"
            }
        }
    }
}

/// Operational state of the pool. Controls which actions are allowed.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum OperationalState {
    /// Normal operation: all actions allowed.
    #[default]
    Active,
    /// New lend and borrow disabled; withdraw, repay, collateral, transfer and owner-only actions allowed.
    Frozen,
    /// Full freeze: only owner config allowed (including [`crate::msg::ExecuteMsg::UpdateOwnership`]). [`crate::msg::ExecuteMsg::Liquidate`], [`crate::msg::ExecuteMsg::Repay`],
    /// [`crate::msg::ExecuteMsg::Withdraw`], [`crate::msg::ExecuteMsg::WithdrawReserve`],
    /// [`crate::msg::ExecuteMsg::AddCollateral`], and [`crate::msg::ExecuteMsg::RemoveCollateral`] are blocked —
    /// no funds/collateral in or out, no liquidations.
    Paused,
}

/// Contract config (immutable after instantiation except collateral list). Owner is stored by [`cw_ownable`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
pub struct ContractStateV1 {
    #[serde(rename = "c_n")]
    pub contract_name: String,
    #[serde(rename = "d")]
    pub description: String,
    /// CW20 contract address for the repo token (receipt token for supplied liquidity).
    /// **`Some` immediately** when the pool was instantiated with **`RepoTokenConfig::Existing`**.
    /// **`None` until `reply`** when using **`RepoTokenConfig::New`**, then set after the repo token `SubMsg` succeeds in the same transaction.
    #[serde(default, rename = "atca")]
    pub repo_token_cw20_address: Option<Addr>,
    #[serde(rename = "ld")]
    pub lending_denom: Denom,
    #[serde(rename = "rp")]
    pub rate_params: RateParamsV1,
    #[serde(rename = "lra")]
    pub lender_required_attrs: Vec<String>,
    #[serde(rename = "bra")]
    pub borrower_required_attrs: Vec<String>,
    #[serde(rename = "poa")]
    pub price_oracle_address: Addr,
    pub max_borrower_collateral_types: u32,
    /// LTV must stay below this to borrow or remove collateral.
    #[serde(rename = "mr")]
    pub margin_rate: Decimal256,
    /// LTV at or above this allows liquidation.
    #[serde(rename = "lr")]
    pub liquidation_rate: Decimal256,
    /// Liquidation bonus: collateral seized must be worth at most (repay value × this rate). E.g. 1.02 = 2% bonus.
    #[serde(rename = "lbr")]
    pub liquidation_bonus_rate: Decimal256,
    /// Minimum amount to lend (in lending denom base units). Avoids dust and rounding issues.
    #[serde(rename = "min_lend")]
    pub min_lend: Uint128,
    /// Minimum amount per borrow (in lending denom base units). Independent of [`ContractStateV1::min_lend`].
    #[serde(rename = "min_borrow")]
    pub min_borrow: Uint128,

    /// Supported collateral assets (asset_id and optional haircut). The contract custodian can update via [`crate::msg::ExecuteMsg::UpdateSupportedCollateral`].
    #[serde(rename = "sca", default)]
    pub supported_collateral_assets: Vec<CollateralAssetV1>,

    /// Operational state: Active (all allowed), Frozen (Lend/Borrow blocked; Receive for withdraw/transfer allowed), Paused (contract-custodian config only).
    #[serde(rename = "op", default)]
    pub operational_state: OperationalState,

    /// When set, withdraw with commit_funds: true will emit MsgCommitFundsRequest to this Provenance exchange market. None = no on-chain commit.
    #[serde(rename = "commit_market_id", default)]
    pub commit_market_id: Option<u32>,

    /// Bad-debt handling at liquidation: defer to `deficit_underlying`, or immediate supplier index haircut.
    #[serde(rename = "bdla", default)]
    pub bad_debt_loss_allocation: BadDebtLossAllocation,

    #[serde(rename = "c_a", default)]
    /// The account serving as the custodian of contract operations. The custodian is granted the ability to execute
    /// managerial actions in the contract such as
    /// - set borrower/lender required atttributes
    /// - set contract operational state
    /// - update the contract configuration
    /// - update contract rate parameters
    /// - update the types of collateral supported by the contract
    pub custodian: Option<Addr>,

    /// Legacy single liquidator. Instantiate, migrate, and a config update that writes the
    /// liquidator list store this as null. Kept so older rows that only have `lqr` still load.
    /// Authorization reads [`Self::liquidators`].
    #[serde(rename = "lqr", default)]
    pub liquidator: Option<Addr>,

    /// Addresses that may liquidate when access is liquidator-only, in the order last submitted.
    /// A missing key deserializes as an empty list so older `cs1` rows still load.
    /// An empty list fails the liquidator check.
    #[serde(rename = "lqrs", default)]
    pub liquidators: Vec<Addr>,

    /// Seconds past oracle expiration after which a stored price is unpriceable for
    /// liquidation (valued at $0, not seizable). Fresh prices and last-known prices still
    /// within this bound remain usable. Default 1 hour; capped at 24 hours. `0` disables
    /// last-known prices.
    #[serde(rename = "mlss", default = "default_max_liquidation_staleness_seconds")]
    pub max_liquidation_staleness_seconds: u64,

    /// Who may call Liquidate. Default [`LiquidationAccess::LiquidatorOnly`].
    /// Legacy on-chain JSON may still use `owner_only`; see [`liquidation_access_from_storage_str`].
    #[serde(
        rename = "la",
        default,
        deserialize_with = "deserialize_liquidation_access_from_storage"
    )]
    pub liquidation_access: LiquidationAccess,
}

impl ContractStateV1 {
    /// Repo token CW20 address after instantiate + reply have completed.
    pub fn repo_token_addr(&self) -> Result<Addr, ContractError> {
        self.repo_token_cw20_address
            .clone()
            .ok_or_else(|| illegal_state("repo token not bound"))
    }
}

#[cfg(test)]
mod liquidation_access_storage_tests {
    use super::*;

    #[test]
    fn liquidation_access_from_storage_str_maps_owner_only_to_liquidator_only() {
        assert_eq!(
            liquidation_access_from_storage_str("owner_only").unwrap(),
            LiquidationAccess::LiquidatorOnly
        );
        assert_eq!(
            liquidation_access_from_storage_str("liquidator_only").unwrap(),
            LiquidationAccess::LiquidatorOnly
        );
        assert_eq!(
            liquidation_access_from_storage_str("permissionless").unwrap(),
            LiquidationAccess::Permissionless
        );
        assert!(liquidation_access_from_storage_str("bogus").is_err());
    }
}

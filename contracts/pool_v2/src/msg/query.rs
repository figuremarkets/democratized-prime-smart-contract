use crate::model::{
    query::{BorrowerStatusResponseV1, LenderStatusResponseV1},
    BorrowerPositionResponseV1, CollateralRequirementsResponseV1, ReserveResponseV1,
    StateResponseV1,
};
use cosmwasm_schema::{cw_serde, QueryResponses};
use cosmwasm_std::Uint128;
use cw_ownable::cw_ownable_query;

#[cw_ownable_query]
#[cw_serde]
#[derive(QueryResponses)]
pub enum QueryMsg {
    #[returns(StateResponseV1)]
    GetState {},
    /// Current reserve state (indexes, totals, utilization) plus live APRs (see `ReserveResponseV1`).
    #[returns(ReserveResponseV1)]
    GetReserve {},
    /// Borrower position: debt, collateral amounts, collateral value (USD), borrow-side LTV/health
    /// (fresh prices), liquidation LTV/health (last-known within the liquidation bound), held denoms
    /// omitted from the borrow-side USD total (`unpriceable_collateral`), held denoms omitted
    /// from liquidation LTV (`liquidation_unpriceable_collateral`: not seizable in a partial
    /// liquidation; swept on a write-off), `directed_sale_offer` (present when set, including
    /// after expiry; absent when never set, cancelled, fully filled, deleted by a closed loan
    /// (full repay or write-off), deleted by `Borrow` from zero debt, deleted on expiry
    /// (`Borrow`/`Repay`/`Liquidate`), shrunk to empty by a `Borrow`, `Repay`, or
    /// `Liquidate` re-fit, or shrunk to empty by an `AdjustDirectedCollateralSale` decrease), and
    /// `directed_sale_version` (mutate nonce; `0` if never adjusted; survives fill and cancel). A
    /// stale lending-denom price returns `health: "unknown"` with `health_unknown_reason` and
    /// `loan_to_value: "0"`; `liquidation_health: "unknown"` and `liquidation_ltv: "0"` when that
    /// price is past `max_liquidation_staleness_seconds`.
    #[returns(BorrowerPositionResponseV1)]
    GetBorrowerPosition { address: String },
    /// Collateral required for a given loan amount (for UI). Per-asset `required` entries
    /// include `satisfiable` so amount 0 is not confused with an unquotable feed. When
    /// `borrower` is set, held denoms omitted from existing-collateral credit are named in
    /// `unpriceable_collateral`.
    #[returns(CollateralRequirementsResponseV1)]
    GetCollateralRequirements {
        borrower: Option<String>,
        new_loan_amount: Uint128,
        collateral_assets: Vec<String>,
    },
    /// Borrower status: whether this address is marked require-commit.
    #[returns(BorrowerStatusResponseV1)]
    GetBorrowerStatus { address: String },
    /// Lender status: whether this address must pass commit_funds when withdrawing (per-address require commit on exit).
    /// Underlying lent position comes from the repo_token_cw20 **Balance** query, not this contract.
    #[returns(LenderStatusResponseV1)]
    GetLenderStatus { address: String },
}

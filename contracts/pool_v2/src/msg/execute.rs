use crate::model::{
    BadDebtLossAllocation, CollateralAssetV1, LiquidationAccess, OperationalState, RateParamsV1,
};
use cosmwasm_schema::cw_serde;
use cosmwasm_std::{Decimal256, Int128, Timestamp, Uint128};
use cw20::Cw20ReceiveMsg;
use cw_ownable::cw_ownable_execute;
use std::collections::BTreeMap;

/// How a partial `deficit_underlying` reduction is funded (one mode per call).
#[cw_serde]
pub enum EliminateDeficitFunding {
    /// Contract owner only: use up to `max_underlying` from `accrued_reserve` (no native funds on the message).
    AccruedReserve { max_underlying: Uint128 },
    /// Any sender: attach lending-denom coins; apply up to `min(max_underlying, deficit, sent)`; excess refunded to sender.
    Bank { max_underlying: Uint128 },
}

/// Payload for CW20 Send to this contract. Use with the repo token CW20 Send message.
#[cw_serde]
pub enum Cw20ReceivePayload {
    /// Withdraw underlying amount; send at least the required scaled repo token. Excess is refunded.
    /// When this lender has per-address "require commit on exit" set, pass commit_funds: true.
    Withdraw {
        amount: Uint128,
        /// When this lender has per-address "require commit on exit" set, pass true.
        #[serde(default)]
        commit_funds: Option<bool>,
    },
    /// Withdraw: burn all sent repo token and receive equivalent underlying.
    /// When this lender has per-address "require commit on exit" set, pass commit_funds: true.
    WithdrawExact {
        #[serde(default)]
        commit_funds: Option<bool>,
    },
    /// Transfer repo token (underlying amount) to recipient; send at least required scaled. Excess refunded.
    /// Not allowed when this lender has "require commit on exit" set; they must withdraw with commit_funds first.
    Transfer { recipient: String, amount: Uint128 },
    /// Transfer all sent repo token to recipient.
    /// Not allowed when this lender has "require commit on exit" set; they must withdraw with commit_funds first.
    TransferExact { recipient: String },
}

#[cw_ownable_execute]
#[cw_serde]
pub enum ExecuteMsg {
    /// Lend assets to the pool; sender receives repo token (CW20) balance.
    Lend {},

    /// Called by the repo CW20 contract when a user Sends tokens to this pool. Payload specifies Withdraw/Transfer.
    Receive(Cw20ReceiveMsg),

    /// Borrow against collateral. Starting a loan from zero debt or holding an expired
    /// directed-sale offer deletes the stored offer. A live offer on an open loan is clamped
    /// to collateral still held and scaled down to the payoff cap for the current scaled debt
    /// when fresh prices are available; it never grows and keeps the stored `expires_at`.
    Borrow { amount: Uint128 },

    /// Repay borrowed amount (from info.funds). Full close is `ceil(scaled · borrow_index)`;
    /// excess is refunded. Amounts that do not reduce scaled debt are rejected. A full repay
    /// or an expired offer deletes any stored directed-sale offer; a partial repay clamps a
    /// live offer to the collateral still held and scales it down to the remaining payoff cap
    /// when fresh prices are available.
    Repay {},

    /// Add collateral (from info.funds).
    AddCollateral {},

    /// Remove collateral.
    RemoveCollateral {
        to_remove: BTreeMap<String, Uint128>,
    },

    /// Adjust the sender's outstanding directed collateral sale. Positive amounts add to the
    /// live invitation; negative amounts subtract and clamp at zero per asset. An empty
    /// `adjustments` map (or all zeros) cancels a live offer and ignores `expires_at`; cancel and
    /// decrease fail when there is no live offer (missing, cleared, or expired). An increase with
    /// no live offer starts from empty amounts and does not reuse expired storage. An increase
    /// requires `expires_at` strictly after block time and at most 7 days after it, and replaces
    /// the stored deadline. A decrease ignores `expires_at` and keeps the live offer's deadline.
    /// `version` must equal the stored nonce plus one (query `directed_sale_version`). Fill is
    /// `Liquidate` with a non-empty subset of the unexpired outstanding map, which skips the
    /// pre-state liquidatable gate.
    AdjustDirectedCollateralSale {
        adjustments: BTreeMap<String, Int128>,
        expires_at: Timestamp,
        version: u64,
    },

    /// Liquidate a borrower. Auth follows [`crate::model::LiquidationAccess`] (default liquidator-only).
    /// A live directed-sale offer that contains `collateral_to_seize` (non-empty subset) skips the
    /// pre-state liquidatable check and the load-bearing unpriceable owner check. The write-off
    /// sweep of unpriceable collateral still requires the owner. After state is saved, any
    /// successful liquidation deletes a stored directed-sale offer when scaled debt hits zero,
    /// on a write-off, or when the offer is expired; otherwise it clamps and scales the
    /// remaining live offer (after subtracting the seized amounts) to the remaining payoff cap
    /// when fresh prices are available.
    /// Permissionless still requires the owner when unpriceable collateral is load-bearing or a
    /// write-off would sweep it. Liquidator repays via funds (one coin, lending denom); full
    /// scaled-debt cancel is `ceil(scaled · borrow_index)`, excess refunded. Seized collateral
    /// value must be in [100%, liquidation_bonus_rate] of the amount repaid, except a write-off,
    /// or a full repay that seizes nothing, waives the 100% floor. A write-off requires
    /// pre-seizure priced collateral market value below the debt payoff; otherwise emptying the
    /// map requires the full payoff. A write-off sweeps every
    /// remaining collateral unit to the liquidator. A full repay leaves that collateral in place.
    Liquidate {
        borrower: String,
        /// Asset id -> amount to seize from the borrower. Market value (display_price_usd × amount / 10^precision) must be in [100%, liquidation_bonus_rate] of amount repaid.
        /// Empty (or all zeros) is allowed only when nothing priceable is held: a partial repay writes the residual off and sweeps, and a full repay leaves the collateral with the borrower.
        collateral_to_seize: BTreeMap<String, Uint128>,
    },

    /// Update supported collateral assets (custodian only).
    UpdateSupportedCollateral {
        to_update: Vec<CollateralAssetV1>,
        to_remove: Vec<String>,
    },

    /// Withdraw accrued protocol reserve (contract owner only; no funds). Pays `min(backed, bank)`
    /// to the recipient, or to the contract owner if recipient is None, where backed reserve is
    /// `min(accrued_reserve, bank + B − L)`. Uncollected reserve stays booked. Every response
    /// includes `accrued_reserve_remaining` and `unbacked_reserve_writeoff`, including when the
    /// value is 0. Only reserve above `bank + B − L` is written off. Blocked while
    /// `deficit_underlying` is positive.
    WithdrawReserve {
        /// Address to receive the reserve; if None, sends to the contract owner.
        recipient: Option<String>,
    },

    /// Reduce `deficit_underlying`. **`accrued_reserve`:** contract owner only. **`bank`:** any account may send lending coins. See `EliminateDeficitFunding`; partial clearance allowed.
    EliminateDeficit { funding: EliminateDeficitFunding },

    /// Pro-rata `liquidity_index` haircut on `min(max_amount, deficit_underlying)` (contract owner, no funds). Fails if applied loss is not strictly below `total_liquidity` (same as immediate bad-debt haircut).
    SocializeDeficit { max_amount: Uint128 },

    /// Set operational state (contract owner or custodian). Active / Frozen / Paused.
    SetOperationalState { state: OperationalState },

    /// Set required lender attributes (custodian only). Sender must have all of these to Lend or receive Transfer. Empty list = no check.
    SetLenderRequiredAttrs { lender_required_attrs: Vec<String> },

    /// Set required borrower attributes (custodian only). Sender must have all of these to Borrow, AddCollateral, or RemoveCollateral. Empty list = no check.
    SetBorrowerRequiredAttrs {
        borrower_required_attrs: Vec<String>,
    },

    /// Update contract config (custodian only). Only provided (non-null) fields are updated. After apply, margin_rate < liquidation_rate and liquidation_bonus_rate * margin_rate < 1.
    UpdateContractConfig {
        margin_rate: Option<Decimal256>,
        liquidation_rate: Option<Decimal256>,
        liquidation_bonus_rate: Option<Decimal256>,
        price_oracle_address: Option<String>,
        min_lend: Option<Uint128>,
        min_borrow: Option<Uint128>,
        max_borrower_collateral_types: Option<u32>,
        /// When set: set Provenance **commit** market id. Omitted (or JSON `null`) = no change to this field.
        #[serde(default)]
        commit_market_id: Option<u32>,
        /// When set: updates [`crate::model::BadDebtLossAllocation`] (how bad-debt liquidation hits suppliers).
        /// Changing the value is rejected while **`deficit_underlying`** on the reserve is positive.
        #[serde(default)]
        bad_debt_loss_allocation: Option<BadDebtLossAllocation>,
        /// If provided, custodianship will be transferred to the given account.
        custodian: Option<String>,
        /// If provided, replaces the liquidator list with this one address and stores `lqr` as null.
        /// Cannot be set together with `liquidators`.
        liquidator: Option<String>,
        /// If provided, replaces the liquidator list in this order and stores `lqr` as null.
        /// Cannot be set together with `liquidator`. Omitted leaves the stored list unchanged.
        #[serde(default)]
        liquidators: Option<Vec<String>>,
        /// Seconds past oracle expiration after which a stored price is unpriceable for
        /// liquidation. Omitted / JSON `null` = no change. `0` disables last-known. Must be
        /// ≤ [`crate::model::MAX_ALLOWED_LIQUIDATION_STALENESS_SECONDS`] (liquidator-only) or
        /// [`crate::model::MAX_PERMISSIONLESS_LIQUIDATION_STALENESS_SECONDS`] (permissionless).
        #[serde(default)]
        max_liquidation_staleness_seconds: Option<u64>,
        /// Who may call Liquidate. Omitted / JSON `null` = no change. Permissionless requires
        /// last-known ≤ [`crate::model::MAX_PERMISSIONLESS_LIQUIDATION_STALENESS_SECONDS`],
        /// immediate haircut, and `deficit_underlying == 0`. Unpriceable collateral that is
        /// load-bearing still requires the owner.
        #[serde(default)]
        liquidation_access: Option<LiquidationAccess>,
    },

    /// Update interest rate params (custodian only). Full replacement; validated same as at instantiate.
    UpdateRateParams { rate_params: RateParamsV1 },

    /// Per-borrower require-commit (contract owner only). `Some(true)` marks the address,
    /// `Some(false)` stores false, and `None` clears the entry. Enabling requires `commit_market_id`.
    SetBorrowerRequireCommit {
        address: String,
        require: Option<bool>,
    },

    /// Per-address "require commit on exit" for lenders (contract owner only). When set to true for an address,
    /// that lender must pass commit_funds: true in Withdraw/WithdrawExact payloads. None = remove override.
    SetLenderRequireCommitOnExit {
        address: String,
        require: Option<bool>,
    },

    /// Withdraw a lender's supply on their behalf (contract owner only). Burns the lender's repo token and sends underlying to the lender. Use when closing a pool.
    /// Does not check require_commit_on_exit; optionally pass commit_funds: true to emit MsgCommitFundsRequest when commit_market_id is set.
    Withdraw {
        /// Lender whose supply to withdraw; they receive the underlying.
        lender: String,
        /// Max underlying amount to withdraw. If None, withdraws full lent supply.
        amount: Option<Uint128>,
        /// When true and commit_market_id is set, emit MsgCommitFundsRequest for the withdrawn amount to the lender's account. Omitted/None = no commit.
        #[serde(default)]
        commit_funds: Option<bool>,
    },
}

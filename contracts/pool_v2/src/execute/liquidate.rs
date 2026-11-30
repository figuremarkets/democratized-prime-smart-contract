//! # Liquidation
//!
//! Liquidates a borrower whose LTV is at or above the liquidation rate. Auth follows
//! [`crate::model::LiquidationAccess`]: liquidator-only by default, or any sender when the
//! custodian has set **permissionless** and the position is liquidatable even after
//! counting unpriceable holdings at their retained last-known (too-old, non-zero) quotes.
//! A dropped feed with **no** stored quote, or a last-known that would pull LTV back
//! below the liquidation rate, still requires the owner — so a stranger cannot seize
//! the priced remainder of a solvent mixed bag. A write-off that would sweep unpriceable
//! collateral also requires the owner. Dust of a dead feed does not move LTV
//! and does not disable permissionless. The liquidator repays debt and chooses which
//! collateral to seize. The **market value**
//! (`display_price_usd × amount / 10^precision`, no haircut) of seized collateral must be
//! 100% to `liquidation_bonus_rate` of the repay value
//! (e.g. 1.02 = 2% cap; ensures liquidator profit does not exceed the intended bonus).
//! A remainder worth **$0** after the seizure waives only the 100% floor; the bonus cap still
//! applies, so a repay that actually reduces scaled debt can empty only a dust bag. A write-off
//! requires the pre-seizure market value of priced collateral to be below the debt payoff;
//! otherwise emptying the map requires the full payoff. A 1-atom
//! repay is rejected once `borrow_index > 1`, because it floors to zero scaled units. Residual
//! debt against that remainder is booked in the same transaction via `bad_debt_loss_allocation`,
//! and every remaining collateral unit is swept to the liquidator. Invariant: `bad_debt` implies
//! an empty borrower map. A full repay (`new_scaled_debt == 0`) is not a write-off and does not
//! sweep. Unpriceable collateral is not seizable in a partial liquidation; it is swept on a
//! write-off. A position holding only unpriceable collateral is resolved by the owner with an
//! empty seize and any positive repay.
//!
//! **How much must be repaid:** there is no closed-form minimum. Actual repay is
//! `min(sent, ceil(scaled × borrow_index))`. The repay plus seizure must leave the borrower
//! at or below `margin_rate`, which is checked against the real post-state (`new_amounts` and
//! `new_scaled_debt`) rather than predicted up front. Full repayment, a full close, and a
//! remainder whose haircutted USD is zero (unpriceable leftover, or priceable leftover that
//! truncates to $0) are exempt from that health check — residual debt against a zero-value
//! bag is booked as bad debt in the same tx and the leftover units are swept. The attached
//! amount must reduce scaled debt; sub-index repayments are rejected before collateral can be
//! seized. Cancelling all scaled debt requires the ceiled payoff, whether or not the collateral
//! map empties. A write-off requires pre-seizure priced collateral market value below the debt
//! payoff; otherwise emptying the map requires the full payoff.
//!
//! An earlier formula, `r = (D - margin_rate*C) / (1 - liquidation_bonus_rate*margin_rate)`,
//! mixed units: `C` is haircutted collateral USD, but the seizure band bounds the seizure by
//! its *market* (un-haircutted) value, so a $1 repay only removes `haircut * bonus * $1` of
//! health-relevant collateral, not `bonus * $1`. That overstated the requirement by roughly
//! `1/haircut` and forced over-liquidation: the borrower could not be brought to exactly
//! `margin_rate`, only far past it. No corrected closed form exists either, because the
//! liquidator picks which assets to seize and haircuts are per-asset. Step 7b validates the
//! real post-state instead.
//!
//! Collateral with **no stored** oracle price, a **zero** stored price, or last-known older than
//! `max_liquidation_staleness_seconds`, is valued at zero for LTV. It is not seizable in a
//! partial liquidation; it is swept on a write-off. A **stale** stored price still within that
//! bound is used as last-known (not fatal) so liquidations are not frozen by a paused feed. The
//! lending denom must have a stored price within the same bound.
//!
//! **Directed sale:** a live offer whose outstanding map contains `collateral_to_seize`
//! (non-empty, every amount ≤ the offer) skips only the pre-state liquidatable gate and the
//! load-bearing half of the owner gate. The write-off sweep, bonus cap, and post-state health
//! check still apply. An empty seize never matches an offer. The match uses the offer
//! from the start of the call. After debt and collateral are saved, scaled debt of 0
//! clears the row. Otherwise a directed fill starts from the offer minus the seize, and
//! every other successful call starts from the original offer; both are clamped to the
//! collateral just saved and shrunk to the fresh-price payoff cap. An oversized seize
//! with `min_collateral_out` omitted fails the value band and reverts, so the stored offer
//! is unchanged. When that field is set, the signed amounts are a maximum and are fitted
//! to the execution price before the band.
//!
//! **Execution-price fit:** `min_collateral_out` makes `collateral_to_seize` a maximum.
//! Repayment starts at `min(sent, debt payoff, floor of the signed basket in lending denom)`.
//! Each signed amount becomes `floor(amount × cap / basket USD)`, where `cap` is that
//! repayment's USD times `liquidation_bonus_rate`. Amounts are not increased. When the
//! floored amounts are worth less than the repayment, the repayment is lowered to the
//! floored lending value of those amounts. A zero result is dropped. A missing price or
//! an overflow reverts the fill. Each final amount must be at least its minimum (a missing
//! key is zero). If the repayment falls below `min(sent, debt payoff)` and the post-state
//! would be bad debt, the fill reverts and no write-off is booked. The directed-fill flag
//! stays the one decided from the signed map.
//!
//! **Flow (see numbered sections in `liquidate`):** auth → debt/collateral checks → prices →
//! directed-fill match → liquidatable (unless directed) → lending price → sent funds → fit when `min_collateral_out` is set → scaled repay → per-asset checks and dry-run
//! post-seizure → `bad_debt` → owner gate (load-bearing unpriceable unless directed, or a write-off that would
//! sweep unpriceable collateral) → solvent write-off guard (priced market value must be below
//! the debt payoff) → value band (100% floor waived on `bad_debt`, or a full
//! repay that seizes nothing) → post-state
//! health → persist reserve, sweep the remainder on `bad_debt`, collateral, clamp and cap any stored offer → response
//! (collateral send + attrs) → refund excess lending.
//!
//! **Bad debt:** `bad_debt_loss_allocation` on contract state chooses **deferred** (`deficit_underlying`)
//! vs **immediate** (pro-rata `liquidity_index` haircut in the same tx; see `apply_pro_rata_liquidity_index_haircut`).

use crate::constants::{
    ATTRIBUTE_ACTION_NAME, ATTRIBUTE_AMOUNT, ATTRIBUTE_BAD_DEBT_LOSS_ALLOCATION,
    ATTRIBUTE_BAD_DEBT_UNDERLYING, ATTRIBUTE_BORROWER, ATTRIBUTE_COLLATERAL_JSON,
    ATTRIBUTE_DEFICIT_UNDERLYING, ATTRIBUTE_DIRECTED_SALE, ATTRIBUTE_LIQUIDATION_ACCESS,
    ATTRIBUTE_LIQUIDATOR, ATTRIBUTE_SCALED_AMOUNT, ATTRIBUTE_SWEPT_COLLATERAL_JSON,
};
use crate::execute::directed_sale_sync::{
    sync_directed_sale_after_debt_decrease, ListingAfterDebt,
};
use crate::model::directed_sale::{
    is_live, is_seize_within_offer, scale_to_cap, subtract_seize, ScaleToCap,
};
use crate::model::error::{illegal_argument, illegal_state, not_found, ContractError};
use crate::model::health::BorrowerHealthV1;
use crate::model::BorrowerCollateralV1;
use crate::model::{BadDebtLossAllocation, ContractStateV1, LiquidationAccess};
use crate::storage::{
    get_borrower_collateral, get_contract_state_v1, get_directed_sale_offer, get_scaled_borrow,
    set_borrower_collateral, set_reserve_state_v1, set_scaled_borrow, subtract_total_collateral,
};
use crate::utils::{
    apply_pro_rata_liquidity_index_haircut, assert_liquidator,
    calculate_total_collateral_value_usd, format_as_percent_string,
    get_asset_prices_for_liquidation, get_borrower_health, scaled_to_underlying_borrow,
    scaled_to_underlying_borrow_ceil, underlying_to_scaled_borrow, update_reserve_indexes,
    validate_single_coin_denom, LiquidationPrices, WithRates,
};
use cosmwasm_std::{
    ensure, Addr, Api, BankMsg, Coin, Decimal256, DepsMut, Env, MessageInfo, QuerierWrapper,
    Response, Storage, Timestamp, Uint128,
};
use democratized_prime_lib::common::assert_owner;
use democratized_prime_lib::price_oracle::model::{AssetPriceResponseV1, PriceMapResponse};
use std::collections::{BTreeMap, HashSet};

pub const ACTION: &str = "liquidate";
pub const ASSERT_LIQUIDATOR_ERR: &str = "Only the contract liquidator may liquidate";
pub const ASSERT_OWNER_UNPRICEABLE_ERR: &str =
    "Only the contract owner may liquidate when unpriceable collateral is load-bearing or a write-off would sweep it";

/// Liquidate a borrower whose LTV ≥ liquidation_rate. Auth follows [`LiquidationAccess`].
/// Permissionless still requires the owner when unpriceable collateral is load-bearing
/// (counting last-known of dropped feeds would make the position not liquidatable, or a
/// dropped feed has no stored quote), or when a write-off would sweep unpriceable collateral.
/// Repay debt from funds and seize collateral per `collateral_to_seize`; market value must be
/// 100%–liquidation_bonus_rate of repay, except a write-off, or a full repay that seizes
/// nothing, waives the 100% floor (bonus cap still applies). The resulting post-state must be
/// at or below `margin_rate` — there is no precomputed minimum repay. Residual debt against a
/// zero-value remainder is booked as bad debt and every remaining unit is swept to the
/// liquidator. A write-off requires pre-seizure priced collateral market value below the debt
/// payoff; otherwise emptying the map requires the full payoff. An empty seize is allowed only
/// when the borrower holds nothing priceable. When `min_collateral_out` is set, the signed
/// seize is a maximum and is fitted to the execution price before the value band. See module
/// doc for flow.

#[derive(Clone, Copy)]
pub(crate) struct LiquidationInputs<'a> {
    pub storage: &'a dyn Storage,
    pub querier: &'a QuerierWrapper<'a>,
    pub block_time: Timestamp,
    pub api: &'a dyn Api,
    pub contract: &'a ContractStateV1,
    pub borrow_index: Decimal256,
    pub borrower: &'a str,
    pub signed_seize: &'a BTreeMap<String, Uint128>,
    pub min_collateral_out: Option<&'a BTreeMap<String, Uint128>>,
    /// Coins on a `Liquidate` message, or the numeric `sent` on the quote.
    pub sent: LendingSent<'a>,
    /// Runs the permissionless owner gate when set. The quote leaves this empty.
    pub owner_sender: Option<&'a Addr>,
}

/// Lending-denom amount offered for repayment, before the fit rule lowers it.
///
/// `Funds` is the coins on a `Liquidate` message. `Amount` is the `sent` field on
/// `GetDirectedFillQuote`. The coin check for `Funds` stays after the liquidatable gate.
#[derive(Clone, Copy)]
pub(crate) enum LendingSent<'a> {
    Funds(&'a MessageInfo),
    Amount(u128),
}

/// Amounts decided by [`plan_liquidation`], before `Liquidate` writes them.
pub(crate) struct LiquidationPlan {
    pub borrower_key: String,
    pub debt_payoff: u128,
    pub sent_u128: u128,
    pub actual_repay_underlying: u128,
    pub scaled_repay: u128,
    pub new_scaled_debt: u128,
    pub collateral_to_seize: BTreeMap<String, Uint128>,
    pub seized_value_usd: Decimal256,
    pub min_collateral_value_required: Decimal256,
    pub max_collateral_value_allowed: Decimal256,
    pub directed_fill: bool,
    pub bad_debt: bool,
    pub bad_debt_underlying_amt: u128,
    pub to_seize: Vec<(String, u128)>,
    pub post_collateral: BorrowerCollateralV1,
    pub stored_offer: Option<crate::model::directed_sale::DirectedSaleOfferV1>,
}

/// Decide the liquidation `Liquidate` would store, or return the error that rejects it.
///
/// Shared by `Liquidate` and `GetDirectedFillQuote`. Nothing is written.
/// `owner_sender` runs the permissionless owner gate. The quote passes `None`.
/// `LiquidationAccess` is not checked here.
pub(crate) fn plan_liquidation(
    input: &LiquidationInputs,
) -> Result<LiquidationPlan, ContractError> {
    let LiquidationInputs {
        storage,
        querier,
        block_time,
        api,
        contract,
        borrow_index,
        borrower,
        signed_seize: collateral_to_seize,
        min_collateral_out,
        sent,
        owner_sender,
    } = *input;
    let borrower_addr = api.addr_validate(borrower.trim())?;
    let borrower_key = borrower_addr.as_str();

    // ---------- 2. Borrower must have debt and collateral ----------
    let scaled_debt = get_scaled_borrow(storage, borrower_key)?;
    ensure!(
        scaled_debt > 0,
        illegal_argument(
            "Borrower has no debt (no scaled borrow on file; may have repaid in full)",
        )
    );
    let debt_underlying = scaled_to_underlying_borrow(scaled_debt, borrow_index)?;
    let debt_payoff = scaled_to_underlying_borrow_ceil(scaled_debt, borrow_index)?;
    ensure!(
        debt_underlying > 0,
        illegal_argument("Borrower has no debt (scaled borrow rounds to zero underlying; dust)",)
    );
    let borrower_collateral = get_borrower_collateral(storage, borrower_key)?;
    ensure!(
        !borrower_collateral.amounts.is_empty(),
        illegal_argument("Borrower has no collateral")
    );

    // ---------- 3. Must be liquidatable (LTV >= liquidation_rate) ----------
    let quoted =
        get_asset_prices_for_liquidation(querier, &block_time, contract, &borrower_collateral)?;
    let asset_prices = &quoted.prices;
    // Nothing priceable: an empty seize is the owner write-off. A non-zero entry still
    // hits the seize ban below. A priced holding with an empty seize is still rejected.
    let holds_priceable_collateral = borrower_collateral
        .amounts
        .iter()
        .any(|(id, amt)| *amt > 0 && !quoted.unpriceable.contains(id));
    let (health, _ltv) = get_borrower_health(
        contract,
        &contract.supported_collateral_assets,
        asset_prices,
        &borrower_collateral,
        Uint128::from(debt_underlying),
    )?;
    let stored_offer = get_directed_sale_offer(storage, borrower_key)?;
    let directed_fill = stored_offer.as_ref().is_some_and(|offer| {
        is_live(offer, block_time) && is_seize_within_offer(&offer.amounts, collateral_to_seize)
    });
    if !directed_fill {
        ensure!(
            health == BorrowerHealthV1::Liquidatable,
            illegal_argument("Borrower is not liquidatable (LTV below liquidation rate)")
        );
    }

    // ---------- 4. Lending denom price (repay valuation for the seizure band) ----------
    let price_lending = asset_prices
        .get(&contract.lending_denom.name)
        .ok_or_else(|| {
            not_found(format!(
                "Price of lending denom is missing: {}",
                contract.lending_denom.name
            ))
        })?;
    ensure!(
        !price_lending.is_zero_price(),
        illegal_state("Lending denom price is zero")
    );
    let bonus = contract.liquidation_bonus_rate;

    // ---------- 5. Attached lending funds; fit; actual repay and scaled repay ----------
    // Only a non-zero amount is required; how much is *enough* is decided by post-state health.
    // The coin check stays here, after the liquidatable gate, so an earlier rejection
    // still wins when the attached funds are also wrong.
    let sent_u128 = match sent {
        LendingSent::Funds(info) => {
            validate_single_coin_denom(info, &contract.lending_denom, Uint128::one())?.u128()
        }
        LendingSent::Amount(amount) => amount,
    };
    // LTV/health use floor debt; cancelling all scaled units requires and collects ceil(s · bi).
    // The directed-fill flag above used the signed map. The fit may shrink both the seize
    // and the repayment; it does not recompute that flag.
    let repay_before_fit = sent_u128.min(debt_payoff);
    let fitted_seize = match min_collateral_out {
        Some(min_out) => Some(fit_seize_to_execution_price(
            collateral_to_seize,
            min_out,
            asset_prices,
            price_lending,
            repay_before_fit,
            bonus,
        )?),
        None => None,
    };
    let actual_repay_underlying = fitted_seize
        .as_ref()
        .map(|(_, repay)| *repay)
        .unwrap_or(repay_before_fit);
    let repayment_lowered = actual_repay_underlying < repay_before_fit;
    let collateral_to_seize = match &fitted_seize {
        Some((amounts, _)) => amounts,
        None => collateral_to_seize,
    };
    let scaled_repay = if actual_repay_underlying >= debt_payoff {
        scaled_debt
    } else {
        underlying_to_scaled_borrow(actual_repay_underlying, borrow_index)?
    };
    ensure!(
        scaled_repay > 0,
        illegal_argument("Repay amount too small to reduce debt")
    );
    let new_scaled_debt = scaled_debt
        .checked_sub(scaled_repay)
        .ok_or_else(|| illegal_state("scaled debt underflow"))?;

    // ---------- 6. Per-asset support/balances; seizure list; dry-run post-seizure ----------
    let actual_repay_value_usd = price_lending.value_usd(actual_repay_underlying)?;
    let min_collateral_value_required = actual_repay_value_usd; // 100% of repay value
    let max_collateral_value_allowed = actual_repay_value_usd.checked_mul(bonus)?;
    let positive_seize_requested = collateral_to_seize.values().any(|amt| !amt.is_zero());
    let allow_empty_seize = !holds_priceable_collateral && !positive_seize_requested;
    if !allow_empty_seize {
        ensure!(
            !collateral_to_seize.is_empty(),
            illegal_argument("collateral_to_seize must specify at least one asset and amount",)
        );
    }

    let supported_ids: HashSet<_> = contract
        .supported_collateral_assets
        .iter()
        .map(|a| a.asset_id.as_str())
        .collect();

    // Value each requested seizure at market (display × amount / 10^precision). Band is on market
    // value so the liquidation bonus cap applies to economic seize size (not haircutted collateral).
    let mut seized_value_usd = Decimal256::zero();
    for (asset_id, seize_amount) in collateral_to_seize {
        if seize_amount.is_zero() {
            continue;
        }
        ensure!(
            supported_ids.contains(asset_id.as_str()),
            illegal_argument(format!(
                "Unsupported collateral asset in collateral_to_seize: {}",
                asset_id
            ))
        );
        let borrower_has = *borrower_collateral
            .amounts
            .get(asset_id.as_str())
            .unwrap_or(&0);
        ensure!(
            borrower_has >= seize_amount.u128(),
            illegal_argument(format!(
                "Borrower has insufficient collateral for {}: have {}, requested {}",
                asset_id, borrower_has, seize_amount
            ))
        );
        ensure!(
            !quoted.unpriceable.contains(asset_id),
            illegal_argument(format!(
                "Cannot seize unpriceable collateral (no stored, zero, or over-stale oracle price): {}",
                asset_id
            ))
        );
        let price = asset_prices
            .get(asset_id)
            .ok_or_else(|| not_found(format!("Price of asset: {}", asset_id)))?;
        let value = price.value_usd(seize_amount.u128())?;
        seized_value_usd = seized_value_usd.checked_add(value)?;
    }

    let to_seize: Vec<(String, u128)> = collateral_to_seize
        .iter()
        .filter(|(_, amt)| !amt.is_zero())
        .map(|(id, amt)| (id.clone(), amt.u128()))
        .collect();
    if !allow_empty_seize {
        ensure!(
            !to_seize.is_empty(),
            illegal_argument(
                "collateral_to_seize must contain at least one asset with positive amount",
            )
        );
    }

    // Dry-run remaining borrower collateral after this seizure (detect a $0 remainder
    // before the value band, so the 100% floor can be waived when nothing of value is left).
    let mut new_amounts = borrower_collateral.amounts.clone();
    for (asset_id, seize_amt) in &to_seize {
        let cur = *new_amounts.get(asset_id).unwrap_or(&0);
        let remaining = cur
            .checked_sub(*seize_amt)
            .ok_or_else(|| illegal_state("collateral underflow"))?;
        if remaining > 0 {
            new_amounts.insert(asset_id.clone(), remaining);
        } else {
            new_amounts.remove(asset_id);
        }
    }
    let post_collateral = BorrowerCollateralV1 {
        amounts: new_amounts,
    };
    let post_collateral_value_usd = calculate_total_collateral_value_usd(
        &post_collateral,
        asset_prices,
        &contract.supported_collateral_assets,
    )?;
    // One definition, used by the owner gate, the floor waiver, the ceiled-payoff guard,
    // the health exemption, and persistence. A full repay is not a write-off.
    let bad_debt = new_scaled_debt > 0 && post_collateral_value_usd.is_zero();
    // A price fit that collects less than min(sent, debt payoff) must not open a write-off.
    // The unreduced repayment still takes the existing bad-debt path.
    ensure!(
        !(repayment_lowered && bad_debt),
        illegal_argument("Fitting the repayment to the execution price would book bad debt",)
    );
    if let Some(sender) = owner_sender {
        require_owner_for_unpriceable(
            storage,
            sender,
            contract,
            &quoted,
            &borrower_collateral,
            debt_underlying,
            bad_debt,
            &post_collateral,
            directed_fill,
        )?;
    }

    // Priced collateral is summed at market (`value_usd`, no haircut), the same measure as the
    // seizure band. Unpriceable holdings and ids missing from `asset_prices` count as $0, so an
    // all-unpriceable or mixed-bag write-off still proceeds when the priced slice is short.
    // At exactly C = D the full close (not this short repay) is the valid path.
    let mut pre_priced_market_value_usd = Decimal256::zero();
    for (asset_id, amt) in borrower_collateral.amounts.iter() {
        if *amt == 0 || quoted.unpriceable.contains(asset_id) {
            continue;
        }
        let Some(price) = asset_prices.get(asset_id) else {
            continue;
        };
        pre_priced_market_value_usd =
            pre_priced_market_value_usd.checked_add(price.value_usd(*amt)?)?;
    }
    let debt_payoff_value_usd = price_lending.value_usd(debt_payoff)?;
    // Accepted risk. While D <= C < D * liquidation_bonus_rate,
    // liquidator profit is capped at C - D (the borrower's remaining value)
    // and falls to 0 as C approaches D. Below D, a write-off pays the bonus
    // again, so a keeper with no competition may wait for insolvency. Paying
    // more in this band would charge lenders, which is the finding this guard
    // closes. A position reaches the band only if nobody liquidated earlier,
    // while the full bonus was still available. At default rates that window
    // runs from about 1.39*D down to 1.02*D. Mitigation is operational: run
    // the owner liquidator at liquidation_rate.
    ensure!(
        !(bad_debt && pre_priced_market_value_usd >= debt_payoff_value_usd),
        illegal_argument(format!(
            "Collateral market value {} covers debt payoff {}; a liquidation that leaves a $0 remainder must repay the full payoff",
            pre_priced_market_value_usd, debt_payoff_value_usd
        ))
    );

    // ---------- 7. USD band vs repay ----------
    // The 100% floor is waived on a write-off, and on a full repay that seizes nothing
    // (the owner paying an all-unpriceable position off and leaving the collateral).
    let floor_waived = bad_debt || (new_scaled_debt == 0 && seized_value_usd.is_zero());
    ensure!(
        floor_waived || seized_value_usd >= min_collateral_value_required,
        illegal_argument(format!(
            "Collateral to seize value {} is below required 100% of repay value {} \
             (waived on a write-off, or when the repay clears scaled debt and seizes nothing)",
            seized_value_usd, min_collateral_value_required
        ))
    );
    ensure!(
        seized_value_usd <= max_collateral_value_allowed,
        illegal_argument(format!(
            "Collateral to seize value {} exceeds allowed maximum (liquidation_bonus_rate) of repay value {} (borrower protection)",
            seized_value_usd, max_collateral_value_allowed
        ))
    );

    // ---------- 7b. Post-state health: the seizure must actually restore the position ----------
    // Replaces the old closed-form minimum repay (see module doc). Checking the real post-state
    // is haircut-correct by construction, so a liquidator can bring the borrower to exactly
    // margin_rate, including multi-asset seizures whose haircuts differ. Exempt when `bad_debt`
    // (the $0 remainder is swept below) or when the repay clears scaled debt.

    // A write-off routes residual scaled debt to the bad-debt path below. If the liquidator
    // supplied the floored debt but not the ceiled payoff, that residual is a one-unit rounding
    // artefact, not insolvency — reject rather than book it as a loss and sweep collateral.
    ensure!(
        !(bad_debt && sent_u128 >= debt_underlying && sent_u128 < debt_payoff),
        illegal_argument(
            "Cancelling all scaled debt against a zero-value remainder requires the ceiled payoff amount",
        )
    );

    if new_scaled_debt > 0 && !bad_debt {
        let post_debt_underlying = scaled_to_underlying_borrow(new_scaled_debt, borrow_index)?;
        let (post_health, post_ltv) = get_borrower_health(
            contract,
            &contract.supported_collateral_assets,
            asset_prices,
            &post_collateral,
            Uint128::from(post_debt_underlying),
        )?;
        ensure!(
            post_health == BorrowerHealthV1::Healthy,
            illegal_argument(format!(
                "Liquidation would leave the borrower at LTV {} ({:?}), above margin_rate \
                 {}: repay more, or seize more collateral within the bonus cap \
                 (a seizure that empties the borrower collateral map is exempt)",
                format_as_percent_string(post_ltv)?,
                post_health,
                format_as_percent_string(contract.margin_rate)?
            ))
        );
    }

    let bad_debt_underlying_amt = if bad_debt {
        // Cover the aggregate floor drop from cancelling `new_scaled_debt`. `floor(s' · bi)` can
        // be 1 short of `floor(T · bi) − floor((T − s') · bi)`; ceil is at most 1 over exact and
        // keeps implied cash conservative. Immediate haircut still requires the amount `< L`.
        scaled_to_underlying_borrow_ceil(new_scaled_debt, borrow_index)?
    } else {
        0u128
    };

    Ok(LiquidationPlan {
        borrower_key: borrower_key.to_string(),
        debt_payoff,
        sent_u128,
        actual_repay_underlying,
        scaled_repay,
        new_scaled_debt,
        collateral_to_seize: collateral_to_seize.clone(),
        seized_value_usd,
        min_collateral_value_required,
        max_collateral_value_allowed,
        directed_fill,
        bad_debt,
        bad_debt_underlying_amt,
        to_seize,
        post_collateral,
        stored_offer,
    })
}

pub fn liquidate(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    borrower: String,
    collateral_to_seize: &BTreeMap<String, Uint128>,
    min_collateral_out: Option<&BTreeMap<String, Uint128>>,
) -> Result<Response, ContractError> {
    let contract = get_contract_state_v1(deps.storage)?;

    // ---------- 1. Auth and borrower identity ----------
    if matches!(
        contract.liquidation_access,
        LiquidationAccess::LiquidatorOnly
    ) {
        assert_liquidator(&contract, &info.sender, ASSERT_LIQUIDATOR_ERR)?;
    }
    let borrower_addr = deps.api.addr_validate(borrower.trim())?;
    let mut reserve = update_reserve_indexes(deps.storage, &env, &contract.rate_params)?;
    let plan = plan_liquidation(&LiquidationInputs {
        storage: deps.storage,
        querier: &deps.querier,
        block_time: env.block.time,
        api: deps.api,
        contract: &contract,
        borrow_index: reserve.borrow_index,
        borrower: borrower_addr.as_str(),
        signed_seize: collateral_to_seize,
        min_collateral_out,
        sent: LendingSent::Funds(&info),
        owner_sender: Some(&info.sender),
    })?;
    let borrower_key_owned = plan.borrower_key;
    let borrower_key = borrower_key_owned.as_str();
    let sent_u128 = plan.sent_u128;
    let actual_repay_underlying = plan.actual_repay_underlying;
    let scaled_repay = plan.scaled_repay;
    let new_scaled_debt = plan.new_scaled_debt;
    let collateral_to_seize = plan.collateral_to_seize;
    let directed_fill = plan.directed_fill;
    let bad_debt = plan.bad_debt;
    let bad_debt_underlying_amt = plan.bad_debt_underlying_amt;
    let to_seize = plan.to_seize;
    let post_collateral = plan.post_collateral;
    let stored_offer = plan.stored_offer;

    // ---------- 8. Persist reserve aggregates, borrower scaled debt, protocol collateral totals, borrower map ----------
    if bad_debt {
        let scaled_writeoff = new_scaled_debt;
        set_scaled_borrow(deps.storage, borrower_key, 0).map_err(ContractError::Std)?;
        let total_sub = scaled_repay
            .checked_add(scaled_writeoff)
            .ok_or_else(|| illegal_state("scaled repay + writeoff overflow"))?;
        reserve.total_scaled_borrow = reserve
            .total_scaled_borrow
            .checked_sub(total_sub)
            .ok_or_else(|| illegal_state("total_scaled_borrow underflow"))?;
        match contract.bad_debt_loss_allocation {
            BadDebtLossAllocation::ImmediateLiquidityIndexHaircut => {
                apply_pro_rata_liquidity_index_haircut(&mut reserve, bad_debt_underlying_amt)?;
            }
            BadDebtLossAllocation::DeferredToDeficit => {
                reserve.deficit_underlying = reserve
                    .deficit_underlying
                    .checked_add(bad_debt_underlying_amt)
                    .ok_or_else(|| illegal_state("deficit_underlying overflow"))?;
            }
        }
    } else {
        set_scaled_borrow(deps.storage, borrower_key, new_scaled_debt)
            .map_err(ContractError::Std)?;
        reserve.total_scaled_borrow = reserve
            .total_scaled_borrow
            .checked_sub(scaled_repay)
            .ok_or_else(|| illegal_state("total_scaled_borrow underflow"))?;
    }
    set_reserve_state_v1(deps.storage, &reserve)?;

    // Requested seizure and the write-off sweep share one BankMsg. Swept units are not part of
    // `seized_value_usd` (already checked) and are not part of `collateral_json`.
    let mut outgoing: BTreeMap<String, u128> = BTreeMap::new();
    for (asset_id, seize_amt) in &to_seize {
        add_outgoing_amount(&mut outgoing, asset_id, *seize_amt)?;
        subtract_total_collateral(deps.storage, asset_id, *seize_amt)?;
    }
    let mut swept_json: BTreeMap<String, String> = BTreeMap::new();
    if bad_debt {
        for (asset_id, amt) in &post_collateral.amounts {
            if *amt == 0 {
                continue;
            }
            add_outgoing_amount(&mut outgoing, asset_id, *amt)?;
            subtract_total_collateral(deps.storage, asset_id, *amt)?;
            swept_json.insert(asset_id.clone(), amt.to_string());
        }
    }
    let stored_collateral = if bad_debt {
        BorrowerCollateralV1 {
            amounts: BTreeMap::new(),
        }
    } else {
        post_collateral
    };
    set_borrower_collateral(deps.storage, borrower_key, &stored_collateral)?;
    // The seize was matched against `stored_offer` before the band check. Shrink only
    // the listing that survived that check, against the collateral and debt just saved.
    if let Some(offer) = stored_offer {
        let basis = if directed_fill {
            subtract_seize(&offer.amounts, &collateral_to_seize)
        } else {
            offer.amounts
        };
        let saved_scaled = if bad_debt { 0 } else { new_scaled_debt };
        sync_directed_sale_after_debt_decrease(
            deps.storage,
            &deps.querier,
            env.block.time,
            &contract,
            borrower_key,
            ListingAfterDebt {
                new_scaled: saved_scaled,
                borrow_index: reserve.borrow_index,
                basis,
                expires_at: offer.expires_at,
            },
        )?;
    }

    let send_coins: Vec<Coin> = outgoing
        .into_iter()
        .map(|(denom, amount)| Coin {
            denom,
            amount: Uint128::from(amount),
        })
        .collect();
    let collateral_json: BTreeMap<String, String> = to_seize
        .iter()
        .map(|(id, amt)| (id.clone(), amt.to_string()))
        .collect();

    // ---------- 9. Response: collateral BankMsg, standard attributes, optional bad-debt attributes ----------
    // An empty seize that is not a write-off moves no coins. Skip the send rather than
    // emitting a BankMsg with an empty coin list.
    let mut res = Response::new()
        .add_attribute(ATTRIBUTE_ACTION_NAME, ACTION)
        .add_attribute(ATTRIBUTE_LIQUIDATOR, info.sender.as_str())
        .add_attribute(ATTRIBUTE_BORROWER, borrower_key)
        .add_attribute(ATTRIBUTE_AMOUNT, actual_repay_underlying.to_string())
        .add_attribute(ATTRIBUTE_SCALED_AMOUNT, scaled_repay.to_string())
        .add_attribute(
            ATTRIBUTE_COLLATERAL_JSON,
            serde_json::to_string(&collateral_json).unwrap_or_default(),
        )
        .add_attribute(
            ATTRIBUTE_LIQUIDATION_ACCESS,
            contract.liquidation_access.as_str(),
        )
        .add_attribute(ATTRIBUTE_DIRECTED_SALE, directed_fill.to_string());
    if !send_coins.is_empty() {
        res = res.add_message(BankMsg::Send {
            to_address: info.sender.to_string(),
            amount: send_coins,
        });
    }
    if bad_debt {
        res = res
            .add_attribute(
                ATTRIBUTE_BAD_DEBT_UNDERLYING,
                bad_debt_underlying_amt.to_string(),
            )
            .add_attribute(
                ATTRIBUTE_DEFICIT_UNDERLYING,
                reserve.deficit_underlying.to_string(),
            )
            .add_attribute(
                ATTRIBUTE_BAD_DEBT_LOSS_ALLOCATION,
                contract.bad_debt_loss_allocation.as_str(),
            );
        if !swept_json.is_empty() {
            res = res.add_attribute(
                ATTRIBUTE_SWEPT_COLLATERAL_JSON,
                serde_json::to_string(&swept_json).unwrap_or_default(),
            );
        }
    }

    // ---------- 10. Refund excess lending (sent amount above applied repay) ----------
    if sent_u128 > actual_repay_underlying {
        let excess = sent_u128 - actual_repay_underlying;
        res = res.add_message(BankMsg::Send {
            to_address: info.sender.to_string(),
            amount: vec![Coin {
                denom: contract.lending_denom.name.clone(),
                amount: Uint128::from(excess),
            }],
        });
    }

    res.attach_rates(&reserve, &contract.rate_params)
}

/// True when omitting unpriceable holdings is what made the position look liquidatable.
/// Retained last-known quotes are an auth input only — never the acted-on health or seizure
/// band. A missing or zero stored quote cannot be counted, so that holding is treated as load-bearing.
fn unpriceable_is_load_bearing(
    contract: &ContractStateV1,
    quoted: &LiquidationPrices,
    collateral: &BorrowerCollateralV1,
    debt_underlying: u128,
) -> Result<bool, ContractError> {
    if quoted.unpriceable.is_empty() {
        return Ok(false);
    }
    let missing_last_known = quoted.unpriceable.iter().any(|id| {
        collateral.amounts.get(id).copied().unwrap_or(0) > 0
            && !quoted.unpriceable_last_known.contains_key(id)
    });
    if missing_last_known {
        return Ok(true);
    }
    let (health, _) = get_borrower_health(
        contract,
        &contract.supported_collateral_assets,
        &quoted.prices_with_unpriceable_last_known(),
        collateral,
        Uint128::from(debt_underlying),
    )?;
    Ok(health != BorrowerHealthV1::Liquidatable)
}

/// Permissionless owner gate, after the dry-run and before the value band so an auth failure
/// still precedes a band failure. Owner-only is already enforced in step 1.
#[allow(clippy::too_many_arguments)]
fn require_owner_for_unpriceable(
    storage: &dyn Storage,
    sender: &Addr,
    contract: &ContractStateV1,
    quoted: &LiquidationPrices,
    pre_collateral: &BorrowerCollateralV1,
    debt_underlying: u128,
    bad_debt: bool,
    post_collateral: &BorrowerCollateralV1,
    directed_fill: bool,
) -> Result<(), ContractError> {
    if !matches!(
        contract.liquidation_access,
        LiquidationAccess::Permissionless
    ) {
        return Ok(());
    }
    let writeoff_sweeps_unpriceable = bad_debt
        && post_collateral
            .amounts
            .iter()
            .any(|(id, amt)| *amt > 0 && quoted.unpriceable.contains(id));
    // A directed fill is an invitation to seize a named pile, so load-bearing dead
    // collateral outside that pile does not force the owner. A write-off that would
    // sweep unpriceable units the borrower did not list still does.
    let load_bearing = if directed_fill {
        false
    } else {
        unpriceable_is_load_bearing(contract, quoted, pre_collateral, debt_underlying)?
    };
    if load_bearing || writeoff_sweeps_unpriceable {
        assert_owner(storage, sender, ASSERT_OWNER_UNPRICEABLE_ERR)?;
    }
    Ok(())
}

/// Scale `signed` so it is worth at most `repay_before_fit` times the bonus, and cap the
/// repayment by the basket's floored lending-denom value. When the floored amounts are worth
/// less than that repayment, lower it to the floored lending value of those amounts. Amounts
/// are not increased. `min_out` cancels the fill when any final amount is short; it is not
/// the amount seized.
fn fit_seize_to_execution_price(
    signed: &BTreeMap<String, Uint128>,
    min_out: &BTreeMap<String, Uint128>,
    prices: &PriceMapResponse,
    lending_price: &AssetPriceResponseV1,
    repay_before_fit: u128,
    bonus: Decimal256,
) -> Result<(BTreeMap<String, Uint128>, u128), ContractError> {
    let mut amount_value_usd = BTreeMap::new();
    let mut basket_usd = Decimal256::zero();
    for (asset_id, amount) in signed {
        if amount.is_zero() {
            continue;
        }
        let Some(price) = prices.get(asset_id) else {
            return Err(fit_unchanged());
        };
        let Ok(value) = price.value_usd(amount.u128()) else {
            return Err(fit_unchanged());
        };
        let Ok(sum) = basket_usd.checked_add(value) else {
            return Err(fit_unchanged());
        };
        basket_usd = sum;
        amount_value_usd.insert(asset_id.clone(), value);
    }
    let Ok(basket_lending) = lending_price.amount_from_usd_floor(basket_usd) else {
        return Err(fit_unchanged());
    };
    let actual_repay = repay_before_fit.min(basket_lending);
    let Ok(repay_usd) = lending_price.value_usd(actual_repay) else {
        return Err(fit_unchanged());
    };
    let Ok(cap_usd) = repay_usd.checked_mul(bonus) else {
        return Err(fit_unchanged());
    };
    let scaled = match scale_to_cap(signed, &amount_value_usd, cap_usd) {
        ScaleToCap::Unchanged => return Err(fit_unchanged()),
        ScaleToCap::Scaled(amounts) => amounts,
    };
    for (asset_id, min_amt) in min_out {
        let got = scaled.get(asset_id).copied().unwrap_or_else(Uint128::zero);
        ensure!(
            got >= *min_amt,
            illegal_argument(format!("Seized {asset_id} is below min_collateral_out"))
        );
    }
    // Rounding each asset down can leave the seize worth less than `actual_repay`. Collect
    // the greatest lending amount that is still worth no more than the seize. Never add a
    // unit back: that would pay the liquidator more collateral.
    let mut seized_usd = Decimal256::zero();
    for (asset_id, amount) in &scaled {
        let Some(price) = prices.get(asset_id) else {
            return Err(fit_unchanged());
        };
        let Ok(value) = price.value_usd(amount.u128()) else {
            return Err(fit_unchanged());
        };
        let Ok(sum) = seized_usd.checked_add(value) else {
            return Err(fit_unchanged());
        };
        seized_usd = sum;
    }
    let Ok(repay_value_usd) = lending_price.value_usd(actual_repay) else {
        return Err(fit_unchanged());
    };
    let actual_repay = if seized_usd < repay_value_usd {
        let Ok(covered) = lending_price.amount_from_usd_floor(seized_usd) else {
            return Err(fit_unchanged());
        };
        actual_repay.min(covered)
    } else {
        actual_repay
    };
    Ok((scaled, actual_repay))
}

fn fit_unchanged() -> ContractError {
    illegal_argument("Signed collateral could not be fitted to the execution price")
}

fn add_outgoing_amount(
    outgoing: &mut BTreeMap<String, u128>,
    denom: &str,
    amount: u128,
) -> Result<(), ContractError> {
    let slot = outgoing.entry(denom.to_string()).or_insert(0);
    *slot = slot
        .checked_add(amount)
        .ok_or_else(|| illegal_state("outgoing collateral amount overflow"))?;
    Ok(())
}

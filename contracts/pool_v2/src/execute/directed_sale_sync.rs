//! Fit a stored directed-sale listing to the loan that remains after a debt decrease.
//!
//! A directed sale is one outstanding offer of collateral the borrower already holds. The stored
//! amounts are chosen when the offer is adjusted, not tied to the debt. Repay and a successful
//! Liquidate reduce the debt behind it, so the listing can drift out of step: offering more
//! collateral than the borrower still holds, or more than the remaining debt justifies. This
//! module re-fits the listing after the new debt — and any seized collateral — is saved.
//! Borrow fits a live offer against the pre-borrow scaled debt using fresh prices already loaded
//! in `borrow.rs`.

use crate::model::directed_sale::{
    clamp_to_balances, maps_equal_normalized, scale_to_cap, DirectedSaleOfferV1, ScaleToCap,
};
use crate::model::error::ContractError;
use crate::model::ContractStateV1;
use crate::storage::{
    clear_directed_sale_offer, get_borrower_collateral, get_directed_sale_offer,
    set_directed_sale_offer,
};
use crate::utils::{
    drop_unpriceable_collateral, get_price_from_oracle, scaled_to_underlying_borrow_ceil,
};
use cosmwasm_std::{Decimal256, QuerierWrapper, Storage, Timestamp, Uint128};
use democratized_prime_lib::price_oracle::model::{AssetPriceResponseV1, PriceMapResponse};
use std::collections::BTreeMap;

/// Amounts to fit, and the scaled debt those amounts have to stay under.
pub struct ListingAfterDebt {
    pub new_scaled: u128,
    pub borrow_index: Decimal256,
    pub basis: BTreeMap<String, Uint128>,
    pub expires_at: Timestamp,
}

/// Re-fit the stored listing to the loan that remains after a debt decrease.
///
/// Called by Repay and Liquidate after the new scaled debt is saved (and, in a liquidation,
/// the post-seizure collateral). The stored amounts were chosen when the offer was adjusted, not against the debt, so once
/// the debt shrinks they can exceed the collateral the borrower still holds — after a
/// liquidation's seize — or the payoff cap for the remaining debt. This function restores the
/// fit: clamp the amounts to the collateral still held, then, when fresh prices are available,
/// scale them down so the listing's market USD stays within
/// `ceil(scaled × borrow_index)` in lending-denom USD times `liquidation_bonus_rate` — the same
/// USD ceiling Liquidate puts on the value it may seize when it repays the full remaining debt.
///
/// `new_scaled == 0` or an expired listing (`block_time >= expires_at`) deletes the row and does
/// not read prices. An empty `basis` clears the row without reading collateral. A price error, a
/// listed asset with no fresh non-zero price, or a math overflow keeps the clamped amounts: the
/// debt change still commits and only the listing is left unshrunk. The stored nonce and
/// `expires_at` are left as they are.
///
/// When `prefetched_fresh_prices` is `Some`, those borrow-side fresh prices are used and no
/// oracle query is issued.
pub fn sync_directed_sale_after_debt_decrease(
    storage: &mut dyn Storage,
    querier: &QuerierWrapper,
    block_time: Timestamp,
    contract: &ContractStateV1,
    borrower: &str,
    listing: ListingAfterDebt,
    prefetched_fresh_prices: Option<&PriceMapResponse>,
) -> Result<(), ContractError> {
    if listing.new_scaled == 0 || block_time.nanos() >= listing.expires_at.nanos() {
        return clear_directed_sale_offer(storage, borrower);
    }
    if listing.basis.is_empty() {
        return clear_directed_sale_offer(storage, borrower);
    }
    let stored_amounts = get_directed_sale_offer(storage, borrower)?.map(|offer| offer.amounts);
    let balances = get_borrower_collateral(storage, borrower)?;
    let clamped = clamp_to_balances(&listing.basis, &balances.amounts);
    if clamped.is_empty() {
        return clear_directed_sale_offer(storage, borrower);
    }
    let prices = match prefetched_fresh_prices {
        Some(prices) => prices.clone(),
        None => {
            let lending_denom = &contract.lending_denom.name;
            let mut asset_ids: Vec<String> = vec![lending_denom.clone()];
            asset_ids.extend(clamped.keys().cloned());
            let Ok(mut price_data) =
                get_price_from_oracle(querier, &contract.price_oracle_address, &asset_ids, true)
            else {
                return write_amounts(
                    storage,
                    borrower,
                    clamped.clone(),
                    listing.expires_at,
                    stored_amounts.as_ref(),
                );
            };
            if drop_unpriceable_collateral(&mut price_data, lending_denom, &block_time).is_err() {
                return write_amounts(
                    storage,
                    borrower,
                    clamped.clone(),
                    listing.expires_at,
                    stored_amounts.as_ref(),
                );
            }
            price_data
        }
    };
    fit_clamped_amounts(
        storage,
        borrower,
        &clamped,
        &prices,
        contract,
        listing.new_scaled,
        listing.borrow_index,
        listing.expires_at,
        stored_amounts.as_ref(),
    )
}

/// Borrow-side fit using prices already loaded for the health check. `current_scaled` is the
/// scaled debt before the new borrow is saved, so the cap never grows with the borrow.
pub fn fit_live_offer_for_borrow(
    storage: &mut dyn Storage,
    contract: &ContractStateV1,
    borrower: &str,
    current_scaled: u128,
    borrow_index: Decimal256,
    basis: BTreeMap<String, Uint128>,
    expires_at: Timestamp,
    fresh_prices: &PriceMapResponse,
) -> Result<(), ContractError> {
    if basis.is_empty() {
        return clear_directed_sale_offer(storage, borrower);
    }
    let stored_amounts = get_directed_sale_offer(storage, borrower)?.map(|offer| offer.amounts);
    let balances = get_borrower_collateral(storage, borrower)?;
    let clamped = clamp_to_balances(&basis, &balances.amounts);
    if clamped.is_empty() {
        return clear_directed_sale_offer(storage, borrower);
    }
    fit_clamped_amounts(
        storage,
        borrower,
        &clamped,
        fresh_prices,
        contract,
        current_scaled,
        borrow_index,
        expires_at,
        stored_amounts.as_ref(),
    )
}

fn fit_clamped_amounts(
    storage: &mut dyn Storage,
    borrower: &str,
    clamped: &BTreeMap<String, Uint128>,
    prices: &PriceMapResponse,
    contract: &ContractStateV1,
    scaled_debt: u128,
    borrow_index: Decimal256,
    expires_at: Timestamp,
    stored_amounts: Option<&BTreeMap<String, Uint128>>,
) -> Result<(), ContractError> {
    let Some(cap_usd) = payoff_cap_usd(prices, contract, scaled_debt, borrow_index) else {
        return write_amounts(
            storage,
            borrower,
            clamped.clone(),
            expires_at,
            stored_amounts,
        );
    };
    let mut amount_value_usd = BTreeMap::new();
    for (asset_id, amount) in clamped {
        let Some(price) = prices.get(asset_id) else {
            return write_amounts(
                storage,
                borrower,
                clamped.clone(),
                expires_at,
                stored_amounts,
            );
        };
        if price.is_zero_price() {
            return write_amounts(
                storage,
                borrower,
                clamped.clone(),
                expires_at,
                stored_amounts,
            );
        }
        let Ok(value) = price.value_usd(amount.u128()) else {
            return write_amounts(
                storage,
                borrower,
                clamped.clone(),
                expires_at,
                stored_amounts,
            );
        };
        amount_value_usd.insert(asset_id.clone(), value);
    }
    match scale_to_cap(clamped, &amount_value_usd, cap_usd) {
        ScaleToCap::Unchanged => write_amounts(
            storage,
            borrower,
            clamped.clone(),
            expires_at,
            stored_amounts,
        ),
        ScaleToCap::Scaled(amounts) => {
            write_amounts(storage, borrower, amounts, expires_at, stored_amounts)
        }
    }
}

/// `ceil(scaled × borrow_index)` in lending-denom USD, times `liquidation_bonus_rate`.
/// `None` when the lending price or the multiplication cannot be used.
fn payoff_cap_usd(
    prices: &PriceMapResponse,
    contract: &ContractStateV1,
    new_scaled: u128,
    borrow_index: Decimal256,
) -> Option<Decimal256> {
    let price: &AssetPriceResponseV1 = prices.get(&contract.lending_denom.name)?;
    if price.is_zero_price() {
        return None;
    }
    let payoff = scaled_to_underlying_borrow_ceil(new_scaled, borrow_index).ok()?;
    let payoff_usd = price.value_usd(payoff).ok()?;
    payoff_usd.checked_mul(contract.liquidation_bonus_rate).ok()
}

fn write_amounts(
    storage: &mut dyn Storage,
    borrower: &str,
    amounts: BTreeMap<String, Uint128>,
    expires_at: Timestamp,
    stored_amounts: Option<&BTreeMap<String, Uint128>>,
) -> Result<(), ContractError> {
    if amounts.is_empty() {
        return clear_directed_sale_offer(storage, borrower);
    }
    if stored_amounts.is_some_and(|prev| maps_equal_normalized(prev, &amounts)) {
        return Ok(());
    }
    set_directed_sale_offer(
        storage,
        borrower,
        &DirectedSaleOfferV1 {
            amounts,
            expires_at,
        },
    )
}

/// Returns JSON (`denom -> amount string`, or `"{}"` when cleared) if the stored directed-sale
/// offer changed between `before` and `after`; `None` when unchanged.
pub fn updated_directed_sale_offer_json(
    before: Option<&DirectedSaleOfferV1>,
    after: Option<&DirectedSaleOfferV1>,
) -> Option<String> {
    if before == after {
        return None;
    }
    let amounts: BTreeMap<String, String> = after
        .map(|offer| {
            offer
                .amounts
                .iter()
                .map(|(id, amt)| (id.clone(), amt.to_string()))
                .collect()
        })
        .unwrap_or_default();
    Some(serde_json::to_string(&amounts).unwrap_or_default())
}

use crate::constants::{
    ATTRIBUTE_ACTION_NAME, ATTRIBUTE_AMOUNT, ATTRIBUTE_BORROWER,
    ATTRIBUTE_DIRECTED_SALE_OFFER_JSON, ATTRIBUTE_SCALED_AMOUNT,
};
use crate::execute::directed_sale_sync::{
    fit_live_offer_for_borrow, updated_directed_sale_offer_json,
};
use crate::model::directed_sale::is_live;
use crate::model::error::{illegal_argument, illegal_state, invalid_funds, ContractError};
use crate::response::new_commit_message;
use crate::storage::{
    clear_directed_sale_offer, get_borrower_collateral, get_borrower_require_commit,
    get_contract_state_v1, get_directed_sale_offer, get_scaled_borrow, set_reserve_state_v1,
    set_scaled_borrow,
};
use crate::utils::{
    debt_after_borrow, get_asset_prices_for_borrower, get_borrower_health,
    reserve_totals_and_cash_u128, update_reserve_indexes, validate_borrower_attrs,
    validate_borrower_is_healthy, WithRates,
};
use cosmwasm_std::{ensure, BankMsg, Coin, DepsMut, Env, MessageInfo, Response, Uint128};

pub const ACTION: &str = "borrow";

/// Borrow: user receives lending-denom coins up to the requested amount. Requires collateral,
/// borrower attributes, and LTV (existing + new debt vs collateral value) below margin_rate.
/// Amount is capped by pool cash (`reserve_totals_and_cash_u128`: floored lend minus borrow minus
/// deficit, **saturating at zero**). We accrue interest, then add
/// the borrow to the user's scaled debt and send the coins.
pub fn borrow(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    amount: Uint128,
) -> Result<Response, ContractError> {
    ensure!(
        !amount.is_zero(),
        illegal_argument("Borrow amount must be positive")
    );
    let contract = get_contract_state_v1(deps.storage)?;
    ensure!(
        amount >= contract.min_borrow,
        illegal_argument(format!(
            "Borrow amount must be at least {} (min_borrow)",
            contract.min_borrow
        ))
    );
    ensure!(info.funds.is_empty(), invalid_funds("No funds accepted"));
    validate_borrower_attrs(
        &deps.querier,
        info.sender.as_str(),
        &contract.borrower_required_attrs,
    )?;

    let commit_funds: bool = get_borrower_require_commit(deps.storage, &info.sender)?;

    let mut reserve = update_reserve_indexes(deps.storage, &env, &contract.rate_params)?;

    let (_total_liquidity_u128, _total_borrow_u128, cash) = reserve_totals_and_cash_u128(&reserve)?;
    ensure!(
        amount.u128() <= cash,
        illegal_argument(format!(
            "Insufficient liquidity: borrow amount {} exceeds available cash {}",
            amount, cash
        ))
    );

    let borrower_collateral = get_borrower_collateral(deps.storage, info.sender.as_str())?;
    ensure!(
        !borrower_collateral.amounts.is_empty(),
        illegal_argument("Cannot borrow without collateral; add collateral first")
    );

    let current_scaled = get_scaled_borrow(deps.storage, info.sender.as_str())?;
    // LTV uses floored recorded debt. Using current_underlying + amount would understate it
    // (ceil on mint) and could allow a borrow slightly above margin_rate.
    let (scaled_delta, new_scaled, debt_after_u128) =
        debt_after_borrow(current_scaled, amount.u128(), reserve.borrow_index)?;
    let debt_after = Uint128::from(debt_after_u128);

    let asset_prices = get_asset_prices_for_borrower(
        &deps.querier,
        &env.block.time,
        &contract,
        &borrower_collateral,
    )?;
    let (health, loan_to_value) = get_borrower_health(
        &contract,
        &contract.supported_collateral_assets,
        &asset_prices,
        &borrower_collateral,
        debt_after,
    )?;
    validate_borrower_is_healthy(health, loan_to_value, &contract)?;

    let before_offer = get_directed_sale_offer(deps.storage, info.sender.as_str())?;
    let updated_offer_json = if let Some(offer) = before_offer.as_ref() {
        if current_scaled == 0 || !is_live(offer, env.block.time) {
            clear_directed_sale_offer(deps.storage, info.sender.as_str())?;
        } else {
            fit_live_offer_for_borrow(
                deps.storage,
                &contract,
                info.sender.as_str(),
                current_scaled,
                reserve.borrow_index,
                offer.amounts.clone(),
                offer.expires_at,
                &asset_prices,
            )?;
        }
        let after_offer = get_directed_sale_offer(deps.storage, info.sender.as_str())?;
        updated_directed_sale_offer_json(before_offer.as_ref(), after_offer.as_ref())
    } else {
        None
    };

    set_scaled_borrow(deps.storage, info.sender.as_str(), new_scaled)?;

    reserve.total_scaled_borrow = reserve
        .total_scaled_borrow
        .checked_add(scaled_delta)
        .ok_or_else(|| illegal_state("overflow: total_scaled_borrow + scaled_delta"))?;
    // Ensure the updated scaled total can still be materialized as underlying
    // (scaled * borrow_index) before persisting state.
    reserve.total_borrow()?;
    set_reserve_state_v1(deps.storage, &reserve)?;

    let send_msg = BankMsg::Send {
        to_address: info.sender.to_string(),
        amount: vec![Coin {
            denom: contract.lending_denom.name.clone(),
            amount,
        }],
    };

    let mut res = Response::new()
        .add_message(send_msg)
        .add_attribute(ATTRIBUTE_ACTION_NAME, ACTION)
        .add_attribute(ATTRIBUTE_BORROWER, info.sender.as_str())
        .add_attribute(ATTRIBUTE_AMOUNT, amount.to_string())
        .add_attribute(ATTRIBUTE_SCALED_AMOUNT, scaled_delta.to_string());
    if let Some(offer_json) = updated_offer_json {
        res = res.add_attribute(ATTRIBUTE_DIRECTED_SALE_OFFER_JSON, offer_json);
    }

    if commit_funds {
        let commit_msg = new_commit_message(
            &contract,
            &env.contract.address,
            &ACTION,
            &info.sender,
            vec![contract.lending_denom.to_prov_coin(amount)],
        )?;
        res = res.add_message(commit_msg);
    }

    res.attach_rates(&reserve, &contract.rate_params)
}

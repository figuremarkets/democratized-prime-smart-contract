use crate::constants::{
    ATTRIBUTE_ACTION_NAME, ATTRIBUTE_AMOUNT, ATTRIBUTE_BORROWER,
    ATTRIBUTE_DIRECTED_SALE_OFFER_JSON, ATTRIBUTE_SCALED_AMOUNT,
};
use crate::execute::directed_sale_sync::{
    sync_directed_sale_after_debt_decrease, updated_directed_sale_offer_json, ListingAfterDebt,
};
use crate::model::error::{illegal_argument, illegal_state, ContractError};
use crate::response::new_commit_message;
use crate::storage::{
    clear_directed_sale_offer, get_borrower_require_commit, get_contract_state_v1,
    get_directed_sale_offer, get_scaled_borrow, set_reserve_state_v1, set_scaled_borrow,
};
use crate::utils::{
    scaled_to_underlying_borrow_ceil, underlying_to_scaled_borrow, update_reserve_indexes,
    validate_single_coin_denom, WithRates,
};
use cosmwasm_std::{ensure, BankMsg, Coin, DepsMut, Env, MessageInfo, Response, Uint128};

pub const ACTION: &str = "repay";

/// Repay with funds in the message. Full close charges ceil(scaled × borrow_index); excess
/// over that is refunded. Amounts that do not reduce scaled debt are rejected.
pub fn repay(deps: DepsMut, env: Env, info: MessageInfo) -> Result<Response, ContractError> {
    let contract = get_contract_state_v1(deps.storage)?;
    let amount = validate_single_coin_denom(&info, &contract.lending_denom, Uint128::new(1))?;
    let amount = amount.u128();

    let mut reserve = update_reserve_indexes(deps.storage, &env, &contract.rate_params)?;

    let commit_funds: bool = get_borrower_require_commit(deps.storage, &info.sender)?;

    let scaled_debt = get_scaled_borrow(deps.storage, info.sender.as_str())?;
    ensure!(scaled_debt > 0, illegal_argument("No borrow to repay"));
    // Close charges ceil(s · bi) so Σ ceil covers aggregate floor((Σ s) · bi). Queries stay floor.
    let debt_underlying = scaled_to_underlying_borrow_ceil(scaled_debt, reserve.borrow_index)?;
    let repay_underlying = amount.min(debt_underlying);
    // When repaying in full (repay_underlying >= debt_underlying), use scaled_debt directly to
    // avoid double-floor dust: floor(floor(s·bi)/index) can be < scaled_debt, leaving
    // irremovable scaled debt (e.g. scaled_debt=99, index=1.05 → floor debt=103,
    // floor(103/1.05)=98, leaving 1 scaled unit stuck forever).
    let scaled_repay = if repay_underlying >= debt_underlying {
        scaled_debt
    } else {
        underlying_to_scaled_borrow(repay_underlying, reserve.borrow_index)?
    };
    ensure!(
        scaled_repay > 0,
        illegal_argument("Repay amount too small to reduce debt")
    );

    let new_scaled = scaled_debt.checked_sub(scaled_repay).ok_or_else(|| {
        illegal_state("underflow: borrower scaled debt (scaled_debt - scaled_repay)")
    })?;
    set_scaled_borrow(deps.storage, info.sender.as_str(), new_scaled)?;

    reserve.total_scaled_borrow = reserve
        .total_scaled_borrow
        .checked_sub(scaled_repay)
        .ok_or_else(|| illegal_state("underflow: total_scaled_borrow - scaled_repay"))?;
    set_reserve_state_v1(deps.storage, &reserve)?;

    // A closed loan or an expired listing deletes the row. A smaller live loan clamps the
    // listing to collateral still held, then shrinks it when fresh prices put it above the
    // payoff cap. A price or math failure keeps the clamped amounts. When the stored offer
    // changes, `directed_sale_offer_json` reports the updated map (or `"{}"` when cleared).
    let before_offer = get_directed_sale_offer(deps.storage, info.sender.as_str())?;
    let updated_offer_json = if let Some(offer) = before_offer.as_ref() {
        if new_scaled == 0 {
            clear_directed_sale_offer(deps.storage, info.sender.as_str())?;
        } else {
            sync_directed_sale_after_debt_decrease(
                deps.storage,
                &deps.querier,
                env.block.time,
                &contract,
                info.sender.as_str(),
                ListingAfterDebt {
                    new_scaled,
                    borrow_index: reserve.borrow_index,
                    basis: offer.amounts.clone(),
                    expires_at: offer.expires_at,
                },
                None,
            )?;
        }
        let after_offer = get_directed_sale_offer(deps.storage, info.sender.as_str())?;
        updated_directed_sale_offer_json(before_offer.as_ref(), after_offer.as_ref())
    } else {
        None
    };

    let mut res = Response::new()
        .add_attribute(ATTRIBUTE_ACTION_NAME, ACTION)
        .add_attribute(ATTRIBUTE_BORROWER, info.sender.as_str())
        .add_attribute(ATTRIBUTE_AMOUNT, repay_underlying.to_string())
        .add_attribute(ATTRIBUTE_SCALED_AMOUNT, scaled_repay.to_string());
    if let Some(offer_json) = updated_offer_json {
        res = res.add_attribute(ATTRIBUTE_DIRECTED_SALE_OFFER_JSON, offer_json);
    }

    // Refund excess: user may send more than current debt (e.g. "pay full"); we only apply min.
    if amount > repay_underlying {
        let excess = Uint128::new(amount)
            .checked_sub(Uint128::new(repay_underlying))?
            .u128();
        res = res.add_message(BankMsg::Send {
            to_address: info.sender.to_string(),
            amount: vec![Coin {
                denom: contract.lending_denom.name.clone(),
                amount: Uint128::from(excess),
            }],
        });

        if commit_funds {
            let commit_msg = new_commit_message(
                &contract,
                &env.contract.address,
                ACTION,
                &info.sender,
                vec![contract.lending_denom.to_prov_coin(excess)],
            )?;
            res = res.add_message(commit_msg);
        }
    }

    res.attach_rates(&reserve, &contract.rate_params)
}

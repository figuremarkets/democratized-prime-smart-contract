//! Unit tests for [`crate::utils::assert_liquidator`].

use crate::model::contract_state::ContractStateV1;
use crate::model::error::ContractError;
use crate::model::{Denom, OperationalState, RateParamsV1};
use crate::tests::query::common::{LIQUIDATOR, OWNER, SOME_USER};
use crate::utils::assert_liquidator;
use cosmwasm_std::{Addr, Decimal256, Uint128};
use std::str::FromStr;

fn contract_state_with_liquidators(liquidators: &[&str]) -> ContractStateV1 {
    ContractStateV1 {
        contract_name: "test".to_string(),
        description: "".to_string(),
        repo_token_cw20_address: Some(Addr::unchecked("repo_cw20")),
        lending_denom: Denom::new("lend", 6u32),
        rate_params: RateParamsV1 {
            target_rate: Decimal256::from_str("0.06").unwrap(),
            min_rate: Decimal256::from_str("0.01").unwrap(),
            max_rate: Decimal256::from_str("0.50").unwrap(),
            kink_utilization: Decimal256::from_str("0.80").unwrap(),
            reserve_factor: Decimal256::from_str("0.10").unwrap(),
            fee_model: Default::default(),
            flat_fee_apr: Decimal256::zero(),
            seconds_per_year: 31_536_000,
        },
        lender_required_attrs: vec![],
        borrower_required_attrs: vec![],
        price_oracle_address: Addr::unchecked("oracle"),
        max_borrower_collateral_types: 5,
        margin_rate: Decimal256::from_str("0.80").unwrap(),
        liquidation_rate: Decimal256::from_str("0.90").unwrap(),
        liquidation_bonus_rate: Decimal256::from_ratio(102u128, 100u128),
        min_lend: Uint128::new(1),
        min_borrow: Uint128::new(1),
        supported_collateral_assets: vec![],
        operational_state: OperationalState::Active,
        commit_market_id: None,
        bad_debt_loss_allocation: Default::default(),
        custodian: Some(Addr::unchecked(OWNER)),
        liquidator: None,
        liquidators: liquidators.iter().copied().map(Addr::unchecked).collect(),
        max_liquidation_staleness_seconds: 3600,
        liquidation_access: Default::default(),
    }
}

#[test]
fn assert_liquidator_succeeds_for_each_listed_sender() {
    let state = contract_state_with_liquidators(&[LIQUIDATOR, SOME_USER]);
    for sender in [LIQUIDATOR, SOME_USER] {
        assert_liquidator(&state, &Addr::unchecked(sender), "only liquidator allowed")
            .unwrap_or_else(|err| panic!("listed sender {} should pass: {:?}", sender, err));
    }
}

#[test]
fn assert_liquidator_fails_for_sender_not_in_list() {
    let state = contract_state_with_liquidators(&[LIQUIDATOR]);
    let err =
        assert_liquidator(&state, &Addr::unchecked(OWNER), "only liquidator allowed").unwrap_err();

    assert!(matches!(
        err,
        ContractError::NotAuthorizedError { message } if message == "only liquidator allowed"
    ));
}

#[test]
fn assert_liquidator_fails_when_list_empty() {
    let state = contract_state_with_liquidators(&[]);
    let err =
        assert_liquidator(&state, &Addr::unchecked(OWNER), "only liquidator allowed").unwrap_err();

    assert!(matches!(
        err,
        ContractError::NotAuthorizedError { message } if message == "contract liquidator not set"
    ));
}

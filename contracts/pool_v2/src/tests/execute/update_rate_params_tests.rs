//! Tests for UpdateRateParams: success (owner updates), failures for non-owner, with funds, invalid params.

use crate::constants::{ATTRIBUTE_ACTION_NAME, ATTRIBUTE_RATE_PARAMS_JSON};
use crate::contract::execute;
use crate::execute::update_rate_params::{ACTION, ASSERT_CUSTODIAN_ERR};
use crate::instantiate::instantiate_contract;
use crate::model::error::ContractError;
use crate::model::{CollateralAssetV1, Denom, FeeModelV1, RateParamsV1};
use crate::msg::{ExecuteMsg, InstantiateMsg, RepoTokenConfig};
use crate::storage::{get_contract_state_v1, get_reserve_state_v1};
use crate::tests::query::common::{CUSTODIAN, LIQUIDATOR, OWNER, SOME_USER};
use crate::tests::response_attrs::assert_response_lend_borrow_rates_match_reserve;
use crate::utils::compute_effective_reserve;
use cosmwasm_std::testing::{message_info, mock_env, MockApi};
use cosmwasm_std::{
    coin, from_json, to_json_binary, Addr, ContractResult, Decimal256, QuerierResult, SystemError,
    SystemResult, Timestamp, Uint128, WasmQuery,
};
use cosmwasm_std::{Env, MemoryStorage, OwnedDeps};
use democratized_prime_lib::price_oracle::model::{AssetPriceResponseV1, PriceMapResponse};
use democratized_prime_lib::price_oracle::msg::query::QueryMsg as PriceOracleQueryMsg;
use provwasm_mocks::mock_provenance_dependencies;
use std::collections::HashMap;
use std::str::FromStr;

const REPO_TOKEN_CW20: &str = "tp1a07pq74jt05vfmjgk9ksdfkwakzk3cx78xx6sz";
const ORACLE: &str = "tp1kzcmgmx0qmc37tcpxj32ftakfs2upm49xngh7m";

fn default_instantiate_msg() -> InstantiateMsg {
    InstantiateMsg {
        contract_name: "pool-v2-demo".to_string(),
        description: "Test pool v2".to_string(),
        repo_token: RepoTokenConfig::Existing {
            repo_token_cw20_contract_address: REPO_TOKEN_CW20.to_string(),
        },
        lending_denom: Denom::new("uylds.fcc", 6u32),
        rate_params: RateParamsV1 {
            target_rate: Decimal256::from_str("0.09").unwrap(),
            min_rate: Decimal256::from_str("0.0325").unwrap(),
            max_rate: Decimal256::from_str("0.20").unwrap(),
            kink_utilization: Decimal256::from_str("0.90").unwrap(),
            reserve_factor: Decimal256::from_str("0.005").unwrap(),
            fee_model: Default::default(),
            flat_fee_apr: Decimal256::zero(),
            seconds_per_year: 31_536_000,
        },
        lender_required_attrs: vec![],
        borrower_required_attrs: vec![],
        price_oracle_address: ORACLE.to_string(),
        max_borrower_collateral_types: 5,
        max_liquidation_staleness_seconds: 3600,
        margin_rate: Decimal256::from_str("0.80").unwrap(),
        liquidation_rate: Decimal256::from_str("0.90").unwrap(),
        liquidation_bonus_rate: Decimal256::from_ratio(102u128, 100u128),
        min_lend: Uint128::new(1),
        min_borrow: Uint128::new(1),
        supported_collateral_assets: vec![CollateralAssetV1 {
            asset_id: "asset.one".to_string(),
            haircut: Some(Decimal256::percent(80)),
        }],
        commit_market_id: None,
        bad_debt_loss_allocation: Default::default(),
        custodian: CUSTODIAN.to_owned(),
        liquidator: Some(LIQUIDATOR.to_owned()),
        liquidators: None,
        liquidation_access: Default::default(),
    }
}

fn setup_instantiated() -> (
    OwnedDeps<MemoryStorage, MockApi, provwasm_mocks::MockProvenanceQuerier>,
    Env,
) {
    let mut deps = mock_provenance_dependencies();
    deps.api = deps.api.with_prefix("tp");
    let env = mock_env();
    instantiate_contract(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(OWNER), &[]),
        default_instantiate_msg(),
    )
    .expect("instantiate should succeed");
    (deps, env)
}

#[test]
fn update_rate_params_succeeds() {
    let (mut deps, env) = setup_instantiated();

    let new_params = RateParamsV1 {
        target_rate: Decimal256::from_str("0.10").unwrap(),
        min_rate: Decimal256::from_str("0.04").unwrap(),
        max_rate: Decimal256::from_str("0.22").unwrap(),
        kink_utilization: Decimal256::from_str("0.85").unwrap(),
        reserve_factor: Decimal256::from_str("0.01").unwrap(),
        fee_model: Default::default(),
        flat_fee_apr: Decimal256::zero(),
        seconds_per_year: 31_536_000,
    };

    let res = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateRateParams {
            rate_params: new_params.clone(),
        },
    )
    .expect("update_rate_params should succeed");

    assert_eq!(res.attributes[0].key, ATTRIBUTE_ACTION_NAME);
    assert_eq!(res.attributes[0].value, ACTION);
    assert_eq!(res.attributes[1].key, ATTRIBUTE_RATE_PARAMS_JSON);
    let emitted: RateParamsV1 =
        serde_json::from_str(&res.attributes[1].value).expect("rate_params_json");
    assert_eq!(emitted, new_params);

    assert_response_lend_borrow_rates_match_reserve(&res, deps.as_ref().storage);

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(contract.rate_params.target_rate, new_params.target_rate);
    assert_eq!(contract.rate_params.min_rate, new_params.min_rate);
    assert_eq!(contract.rate_params.max_rate, new_params.max_rate);
    assert_eq!(
        contract.rate_params.kink_utilization,
        new_params.kink_utilization
    );
    assert_eq!(
        contract.rate_params.reserve_factor,
        new_params.reserve_factor
    );
}

#[test]
fn update_rate_params_accrues_reserve_to_current_block() {
    let (mut deps, mut env) = setup_instantiated();
    let reserve_before = get_reserve_state_v1(deps.as_ref().storage).unwrap();
    let t_before = reserve_before.last_updated_at.seconds();
    env.block.time = Timestamp::from_seconds(t_before + 31_536_000); // +1 year

    let new_params = RateParamsV1 {
        target_rate: Decimal256::from_str("0.10").unwrap(),
        min_rate: Decimal256::from_str("0.04").unwrap(),
        max_rate: Decimal256::from_str("0.22").unwrap(),
        kink_utilization: Decimal256::from_str("0.85").unwrap(),
        reserve_factor: Decimal256::from_str("0.01").unwrap(),
        fee_model: Default::default(),
        flat_fee_apr: Decimal256::zero(),
        seconds_per_year: 31_536_000,
    };

    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateRateParams {
            rate_params: new_params,
        },
    )
    .expect("update_rate_params should succeed");

    let reserve_after = get_reserve_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(
        reserve_after.last_updated_at, env.block.time,
        "reserve must be accrued to current block so new rate params apply from now"
    );
}

#[test]
fn update_rate_params_fails_for_owner() {
    let (mut deps, env) = setup_instantiated();

    let new_params = RateParamsV1 {
        target_rate: Decimal256::from_str("0.10").unwrap(),
        min_rate: Decimal256::from_str("0.04").unwrap(),
        max_rate: Decimal256::from_str("0.22").unwrap(),
        kink_utilization: Decimal256::from_str("0.85").unwrap(),
        reserve_factor: Decimal256::from_str("0.01").unwrap(),
        fee_model: Default::default(),
        flat_fee_apr: Decimal256::zero(),
        seconds_per_year: 31_536_000,
    };

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(OWNER), &[]),
        ExecuteMsg::UpdateRateParams {
            rate_params: new_params,
        },
    )
    .unwrap_err();

    assert!(matches!(
        err,
        ContractError::NotAuthorizedError { message } if message == ASSERT_CUSTODIAN_ERR
    ));
}

#[test]
fn update_rate_params_fails_for_non_custodian_user() {
    let (mut deps, env) = setup_instantiated();

    let new_params = RateParamsV1 {
        target_rate: Decimal256::from_str("0.10").unwrap(),
        min_rate: Decimal256::from_str("0.04").unwrap(),
        max_rate: Decimal256::from_str("0.22").unwrap(),
        kink_utilization: Decimal256::from_str("0.85").unwrap(),
        reserve_factor: Decimal256::from_str("0.01").unwrap(),
        fee_model: Default::default(),
        flat_fee_apr: Decimal256::zero(),
        seconds_per_year: 31_536_000,
    };

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(SOME_USER), &[]),
        ExecuteMsg::UpdateRateParams {
            rate_params: new_params,
        },
    )
    .unwrap_err();

    assert!(matches!(
        err,
        ContractError::NotAuthorizedError { message } if message == ASSERT_CUSTODIAN_ERR
    ));
}

#[test]
fn update_rate_params_fails_with_funds() {
    let (mut deps, env) = setup_instantiated();

    let new_params = RateParamsV1 {
        target_rate: Decimal256::from_str("0.10").unwrap(),
        min_rate: Decimal256::from_str("0.04").unwrap(),
        max_rate: Decimal256::from_str("0.22").unwrap(),
        kink_utilization: Decimal256::from_str("0.85").unwrap(),
        reserve_factor: Decimal256::from_str("0.01").unwrap(),
        fee_model: Default::default(),
        flat_fee_apr: Decimal256::zero(),
        seconds_per_year: 31_536_000,
    };

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[coin(1, "uylds.fcc")]),
        ExecuteMsg::UpdateRateParams {
            rate_params: new_params,
        },
    )
    .unwrap_err();

    match &err {
        ContractError::InvalidFundsError { message } => {
            assert!(message.contains("No funds accepted"));
        }
        _ => panic!("expected InvalidFundsError, got {:?}", err),
    }
}

#[test]
fn update_rate_params_fails_invalid_min_gt_target() {
    let (mut deps, env) = setup_instantiated();

    let invalid_params = RateParamsV1 {
        target_rate: Decimal256::from_str("0.05").unwrap(),
        min_rate: Decimal256::from_str("0.10").unwrap(), // min > target
        max_rate: Decimal256::from_str("0.20").unwrap(),
        kink_utilization: Decimal256::from_str("0.90").unwrap(),
        reserve_factor: Decimal256::from_str("0.005").unwrap(),
        fee_model: Default::default(),
        flat_fee_apr: Decimal256::zero(),
        seconds_per_year: 31_536_000,
    };

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateRateParams {
            rate_params: invalid_params,
        },
    )
    .unwrap_err();

    match &err {
        ContractError::IllegalArgumentError { message } => {
            assert!(message.contains("rate_params"));
            assert!(message.contains("min_rate"));
        }
        _ => panic!("expected IllegalArgumentError, got {:?}", err),
    }
}

#[test]
fn update_rate_params_fails_reserve_factor_one() {
    let (mut deps, env) = setup_instantiated();

    let invalid_params = RateParamsV1 {
        target_rate: Decimal256::from_str("0.09").unwrap(),
        min_rate: Decimal256::from_str("0.0325").unwrap(),
        max_rate: Decimal256::from_str("0.20").unwrap(),
        kink_utilization: Decimal256::from_str("0.90").unwrap(),
        reserve_factor: Decimal256::one(),
        fee_model: Default::default(),
        flat_fee_apr: Decimal256::zero(),
        seconds_per_year: 31_536_000,
    };

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateRateParams {
            rate_params: invalid_params,
        },
    )
    .unwrap_err();

    match &err {
        ContractError::IllegalArgumentError { message } => {
            assert!(message.contains("reserve_factor"));
        }
        _ => panic!("expected IllegalArgumentError, got {:?}", err),
    }
}

#[test]
fn update_rate_params_fails_invalid_kink_zero() {
    let (mut deps, env) = setup_instantiated();

    let invalid_params = RateParamsV1 {
        target_rate: Decimal256::from_str("0.09").unwrap(),
        min_rate: Decimal256::from_str("0.0325").unwrap(),
        max_rate: Decimal256::from_str("0.20").unwrap(),
        kink_utilization: Decimal256::zero(),
        reserve_factor: Decimal256::from_str("0.005").unwrap(),
        fee_model: Default::default(),
        flat_fee_apr: Decimal256::zero(),
        seconds_per_year: 31_536_000,
    };

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateRateParams {
            rate_params: invalid_params,
        },
    )
    .unwrap_err();

    match &err {
        ContractError::IllegalArgumentError { message } => {
            assert!(message.contains("kink_utilization"));
        }
        _ => panic!("expected IllegalArgumentError, got {:?}", err),
    }
}

#[test]
fn update_rate_params_succeeds_flat_borrow_spread_mode() {
    let (mut deps, env) = setup_instantiated();
    let new_params = RateParamsV1 {
        target_rate: Decimal256::from_str("0.10").unwrap(),
        min_rate: Decimal256::from_str("0.04").unwrap(),
        max_rate: Decimal256::from_str("0.22").unwrap(),
        kink_utilization: Decimal256::from_str("0.85").unwrap(),
        reserve_factor: Decimal256::zero(),
        fee_model: FeeModelV1::FlatBorrowSpread,
        flat_fee_apr: Decimal256::from_str("0.005").unwrap(),
        seconds_per_year: 31_536_000,
    };

    let res = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateRateParams {
            rate_params: new_params.clone(),
        },
    )
    .expect("flat spread update should succeed");

    assert_response_lend_borrow_rates_match_reserve(&res, deps.as_ref().storage);
    let emitted: RateParamsV1 = serde_json::from_str(
        &res.attributes
            .iter()
            .find(|a| a.key == ATTRIBUTE_RATE_PARAMS_JSON)
            .expect("rate_params_json")
            .value,
    )
    .expect("rate_params_json");
    assert_eq!(emitted, new_params);

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(contract.rate_params.fee_model, FeeModelV1::FlatBorrowSpread);
    assert_eq!(contract.rate_params.flat_fee_apr, new_params.flat_fee_apr);
}

#[test]
fn update_rate_params_fails_reserve_factor_with_non_zero_flat_fee() {
    let (mut deps, env) = setup_instantiated();
    let invalid_params = RateParamsV1 {
        target_rate: Decimal256::from_str("0.10").unwrap(),
        min_rate: Decimal256::from_str("0.04").unwrap(),
        max_rate: Decimal256::from_str("0.22").unwrap(),
        kink_utilization: Decimal256::from_str("0.85").unwrap(),
        reserve_factor: Decimal256::from_str("0.01").unwrap(),
        fee_model: FeeModelV1::ReserveFactor,
        flat_fee_apr: Decimal256::from_str("0.001").unwrap(),
        seconds_per_year: 31_536_000,
    };

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateRateParams {
            rate_params: invalid_params,
        },
    )
    .unwrap_err();

    match &err {
        ContractError::IllegalArgumentError { message } => {
            assert!(message.contains("flat_fee_apr"));
            assert!(message.contains("reserve_factor"));
        }
        _ => panic!("expected IllegalArgumentError, got {:?}", err),
    }
}

#[test]
fn update_rate_params_fails_flat_spread_with_non_zero_reserve_factor() {
    let (mut deps, env) = setup_instantiated();
    let invalid_params = RateParamsV1 {
        target_rate: Decimal256::from_str("0.10").unwrap(),
        min_rate: Decimal256::from_str("0.04").unwrap(),
        max_rate: Decimal256::from_str("0.22").unwrap(),
        kink_utilization: Decimal256::from_str("0.85").unwrap(),
        reserve_factor: Decimal256::from_str("0.01").unwrap(),
        fee_model: FeeModelV1::FlatBorrowSpread,
        flat_fee_apr: Decimal256::from_str("0.005").unwrap(),
        seconds_per_year: 31_536_000,
    };

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateRateParams {
            rate_params: invalid_params,
        },
    )
    .unwrap_err();

    match &err {
        ContractError::IllegalArgumentError { message } => {
            assert!(message.contains("reserve_factor"));
            assert!(message.contains("flat_borrow_spread"));
        }
        _ => panic!("expected IllegalArgumentError, got {:?}", err),
    }
}

const SECONDS_PER_YEAR_FIXED_ERR: &str = "rate_params: seconds_per_year must be 31536000";

const LENDING_DENOM: &str = "uylds.fcc";
const COLLATERAL_DENOM: &str = "asset.one";

fn price_entry(price: &str) -> AssetPriceResponseV1 {
    AssetPriceResponseV1::new(Decimal256::from_str(price).unwrap(), 0, u64::MAX)
}

fn set_oracle_prices(
    querier: &mut provwasm_mocks::MockProvenanceQuerier,
    prices: PriceMapResponse,
) {
    let handler = move |query: &WasmQuery| -> QuerierResult {
        match query {
            WasmQuery::Smart { contract_addr, msg } => {
                if contract_addr.as_str() != ORACLE {
                    return SystemResult::Err(SystemError::NoSuchContract {
                        addr: contract_addr.to_string(),
                    });
                }
                match from_json::<PriceOracleQueryMsg>(msg) {
                    Ok(PriceOracleQueryMsg::GetPricesByAsset { .. }) => {
                        SystemResult::Ok(ContractResult::Ok(to_json_binary(&prices).unwrap()))
                    }
                    _ => SystemResult::Err(SystemError::UnsupportedRequest {
                        kind: "unexpected oracle query".to_string(),
                    }),
                }
            }
            _ => SystemResult::Err(SystemError::UnsupportedRequest {
                kind: "expected WasmQuery::Smart".to_string(),
            }),
        }
    };
    querier.mock_querier.update_wasm(handler);
}

/// A custodian update with a non-constant `seconds_per_year` is rejected before indexes accrue.
/// A day of interest on a live borrow would move both indexes and `last_updated_at` if
/// `validate()` ran after `update_reserve_indexes`.
fn assert_custodian_spy_rejected_without_accrual(spy: u64) {
    let (mut deps, mut env) = setup_instantiated();

    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(OWNER), &[coin(1_000, LENDING_DENOM)]),
        ExecuteMsg::Lend {},
    )
    .expect("lend");

    let mut prices = HashMap::new();
    prices.insert(LENDING_DENOM.to_string(), price_entry("1.0"));
    prices.insert(COLLATERAL_DENOM.to_string(), price_entry("1.0"));
    set_oracle_prices(&mut deps.querier, prices);

    execute(
        deps.as_mut(),
        env.clone(),
        message_info(
            &Addr::unchecked(SOME_USER),
            &[coin(1_000, COLLATERAL_DENOM)],
        ),
        ExecuteMsg::AddCollateral {},
    )
    .expect("add collateral");
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(SOME_USER), &[]),
        ExecuteMsg::Borrow {
            amount: Uint128::new(100),
        },
    )
    .expect("borrow");

    env.block.time = Timestamp::from_seconds(env.block.time.seconds() + 86_400);
    let contract_before = get_contract_state_v1(deps.as_ref().storage).unwrap();
    let reserve_before = get_reserve_state_v1(deps.as_ref().storage).unwrap();
    let accrued = compute_effective_reserve(
        deps.as_ref().storage,
        env.block.time,
        &contract_before.rate_params,
    )
    .expect("a day of interest is computable");
    assert_ne!(
        accrued.borrow_index, reserve_before.borrow_index,
        "borrow index must be due to move, or this test no longer catches accrual-before-validate"
    );
    assert_ne!(
        accrued.liquidity_index, reserve_before.liquidity_index,
        "liquidity index must be due to move, or this test no longer catches accrual-before-validate"
    );
    assert_ne!(accrued.last_updated_at, reserve_before.last_updated_at);

    let finding = RateParamsV1 {
        target_rate: Decimal256::one(),
        min_rate: Decimal256::one(),
        max_rate: Decimal256::one(),
        kink_utilization: Decimal256::from_str("0.5").unwrap(),
        reserve_factor: Decimal256::zero(),
        fee_model: Default::default(),
        flat_fee_apr: Decimal256::zero(),
        seconds_per_year: spy,
    };

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateRateParams {
            rate_params: finding,
        },
    )
    .unwrap_err();

    match &err {
        ContractError::IllegalArgumentError { message } => {
            assert_eq!(message, SECONDS_PER_YEAR_FIXED_ERR);
        }
        _ => panic!("expected IllegalArgumentError, got {:?}", err),
    }

    let contract_after = get_contract_state_v1(deps.as_ref().storage).unwrap();
    let reserve_after = get_reserve_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(contract_after.rate_params, contract_before.rate_params);
    assert_eq!(reserve_after.borrow_index, reserve_before.borrow_index);
    assert_eq!(
        reserve_after.liquidity_index,
        reserve_before.liquidity_index
    );
    assert_eq!(
        reserve_after.last_updated_at,
        reserve_before.last_updated_at
    );
}

#[test]
fn update_rate_params_rejects_one_second_year_without_changing_reserve() {
    assert_custodian_spy_rejected_without_accrual(1);
}

#[test]
fn update_rate_params_rejects_leap_year_seconds_without_changing_reserve() {
    assert_custodian_spy_rejected_without_accrual(31_622_400);
}

#[test]
fn update_rate_params_omitted_spy_stores_constant() {
    let (mut deps, env) = setup_instantiated();
    let msg: ExecuteMsg = from_json(
        r#"{"update_rate_params":{"rate_params":{"tr":"0.09","minr":"0.0325","maxr":"0.20","kink":"0.90","rf":"0.005"}}}"#,
    )
    .expect("spy omitted should default");

    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        msg,
    )
    .expect("omitted spy should be accepted");

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(contract.rate_params.seconds_per_year, 31_536_000);

    let bin = crate::contract::query(deps.as_ref(), env, crate::msg::QueryMsg::GetState {})
        .expect("GetState");
    let raw = String::from_utf8(bin.as_ref().to_vec()).expect("GetState json");
    assert!(
        raw.contains("\"spy\":31536000"),
        "GetState should keep spy, got {}",
        raw
    );
}

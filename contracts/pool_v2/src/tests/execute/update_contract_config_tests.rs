//! Tests for UpdateContractConfig: success (single and multiple fields), failures for non-owner,
//! with funds, no fields, and invalid rate combinations.

use crate::constants::{ATTRIBUTE_ACTION_NAME, ATTRIBUTE_CONTRACT_STATE_JSON};
use crate::contract::{execute, query};
use crate::execute::set_operational_state::ASSERT_PERMISSION_ERR;
use crate::execute::update_contract_config::{ACTION, ASSERT_CUSTODIAN_ERR};
use crate::instantiate::instantiate_contract;
use crate::model::error::ContractError;
use crate::model::{
    BadDebtLossAllocation, CollateralAssetV1, Denom, LiquidationAccess, OperationalState,
    RateParamsV1, StateResponseV1, MAX_ALLOWED_LIQUIDATION_STALENESS_SECONDS, MAX_LIQUIDATORS,
    MAX_PERMISSIONLESS_LIQUIDATION_STALENESS_SECONDS,
};
use crate::msg::{ExecuteMsg, InstantiateMsg, QueryMsg, RepoTokenConfig};
use crate::storage::{get_contract_state_v1, get_reserve_state_v1, set_reserve_state_v1};
use crate::tests::query::common::{CUSTODIAN, LIQUIDATOR, NEW_CUSTODIAN, OWNER, SOME_USER};
use cosmwasm_std::testing::{message_info, mock_env, MockApi};
use cosmwasm_std::{coin, from_json, Addr, Decimal256, Response, Uint128};
use cosmwasm_std::{Env, MemoryStorage, OwnedDeps};
use provwasm_mocks::mock_provenance_dependencies;
use std::str::FromStr;

const REPO_TOKEN_CW20: &str = "tp1a07pq74jt05vfmjgk9ksdfkwakzk3cx78xx6sz";
const ORACLE: &str = "tp1kzcmgmx0qmc37tcpxj32ftakfs2upm49xngh7m";
/// Another valid Provenance bech32 address (from withdraw_reserve_tests).
const ORACLE_ALT: &str = "tp1tkn2dwfkx7pmjr2rtgqhtrudsv7h8w2tj6eesv";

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
fn update_contract_config_succeeds_single_field() {
    let (mut deps, env) = setup_instantiated();

    execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: Some(Uint128::new(100)),
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .expect("update_contract_config should succeed");

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(contract.min_lend, Uint128::new(100));
    assert_eq!(contract.min_borrow, Uint128::new(1));
    assert_eq!(contract.margin_rate, Decimal256::from_str("0.80").unwrap());
}

#[test]
fn update_contract_config_sets_max_liquidation_staleness_seconds() {
    let (mut deps, env) = setup_instantiated();

    execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: Some(MAX_ALLOWED_LIQUIDATION_STALENESS_SECONDS),
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .expect("update_contract_config should succeed");

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(
        contract.max_liquidation_staleness_seconds,
        MAX_ALLOWED_LIQUIDATION_STALENESS_SECONDS
    );
}

#[test]
fn update_contract_config_sets_liquidation_access() {
    let (mut deps, env) = setup_instantiated();

    update_liquidation_config(
        &mut deps,
        env,
        None,
        Some(LiquidationAccess::Permissionless),
        Some(BadDebtLossAllocation::ImmediateLiquidityIndexHaircut),
    )
    .expect("permissionless with immediate haircut in one message");

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(
        contract.liquidation_access,
        LiquidationAccess::Permissionless
    );
    assert_eq!(
        contract.bad_debt_loss_allocation,
        BadDebtLossAllocation::ImmediateLiquidityIndexHaircut
    );
}

fn update_liquidation_config(
    deps: &mut OwnedDeps<MemoryStorage, MockApi, provwasm_mocks::MockProvenanceQuerier>,
    env: Env,
    max_liquidation_staleness_seconds: Option<u64>,
    liquidation_access: Option<LiquidationAccess>,
    bad_debt_loss_allocation: Option<BadDebtLossAllocation>,
) -> Result<Response, ContractError> {
    execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds,
            liquidation_access,
            commit_market_id: None,
            bad_debt_loss_allocation,
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
}

fn assert_permissionless_staleness_rejected(err: ContractError) {
    match &err {
        ContractError::IllegalArgumentError { message } => {
            assert!(
                message.contains(
                    "max_liquidation_staleness_seconds too high for permissionless liquidation"
                ),
                "message: {}",
                message
            );
        }
        _ => panic!("expected IllegalArgumentError, got {:?}", err),
    }
}

fn assert_permissionless_requires_immediate(err: ContractError) {
    match &err {
        ContractError::IllegalArgumentError { message } => {
            assert!(
                message.contains(
                    "permissionless liquidation requires immediate_liquidity_index_haircut"
                ),
                "message: {}",
                message
            );
        }
        _ => panic!("expected IllegalArgumentError, got {:?}", err),
    }
}

#[test]
fn update_contract_config_rejects_permissionless_when_staleness_already_above_bound() {
    let (mut deps, env) = setup_instantiated();
    update_liquidation_config(
        &mut deps,
        env.clone(),
        Some(MAX_ALLOWED_LIQUIDATION_STALENESS_SECONDS),
        None,
        None,
    )
    .expect("liquidator_only may use the 24h cap");

    update_liquidation_config(
        &mut deps,
        env.clone(),
        None,
        None,
        Some(BadDebtLossAllocation::ImmediateLiquidityIndexHaircut),
    )
    .expect("liquidator_only may use immediate haircut at 24h");

    let err = update_liquidation_config(
        &mut deps,
        env,
        None,
        Some(LiquidationAccess::Permissionless),
        None,
    )
    .unwrap_err();
    assert_permissionless_staleness_rejected(err);
}

#[test]
fn update_contract_config_rejects_raising_staleness_while_permissionless() {
    let (mut deps, env) = setup_instantiated();
    update_liquidation_config(
        &mut deps,
        env.clone(),
        None,
        Some(LiquidationAccess::Permissionless),
        Some(BadDebtLossAllocation::ImmediateLiquidityIndexHaircut),
    )
    .expect("permissionless allowed at the 1h default with immediate haircut");

    let err = update_liquidation_config(
        &mut deps,
        env,
        Some(MAX_PERMISSIONLESS_LIQUIDATION_STALENESS_SECONDS + 1),
        None,
        None,
    )
    .unwrap_err();
    assert_permissionless_staleness_rejected(err);
}

#[test]
fn update_contract_config_rejects_permissionless_and_24h_in_one_message() {
    let (mut deps, env) = setup_instantiated();
    let err = update_liquidation_config(
        &mut deps,
        env,
        Some(MAX_ALLOWED_LIQUIDATION_STALENESS_SECONDS),
        Some(LiquidationAccess::Permissionless),
        Some(BadDebtLossAllocation::ImmediateLiquidityIndexHaircut),
    )
    .unwrap_err();
    assert_permissionless_staleness_rejected(err);
}

#[test]
fn update_contract_config_permissionless_and_1h_in_one_message_from_24h_liquidator_only() {
    let (mut deps, env) = setup_instantiated();
    update_liquidation_config(
        &mut deps,
        env.clone(),
        Some(MAX_ALLOWED_LIQUIDATION_STALENESS_SECONDS),
        None,
        None,
    )
    .expect("liquidator_only may use the 24h cap");

    update_liquidation_config(
        &mut deps,
        env,
        Some(MAX_PERMISSIONLESS_LIQUIDATION_STALENESS_SECONDS),
        Some(LiquidationAccess::Permissionless),
        Some(BadDebtLossAllocation::ImmediateLiquidityIndexHaircut),
    )
    .expect("applying both fields then checking allows tightening last-known with permissionless");

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(
        contract.liquidation_access,
        LiquidationAccess::Permissionless
    );
    assert_eq!(
        contract.max_liquidation_staleness_seconds,
        MAX_PERMISSIONLESS_LIQUIDATION_STALENESS_SECONDS
    );
}

#[test]
fn update_contract_config_rejects_permissionless_while_deferred() {
    let (mut deps, env) = setup_instantiated();
    let err = update_liquidation_config(
        &mut deps,
        env,
        None,
        Some(LiquidationAccess::Permissionless),
        None,
    )
    .unwrap_err();
    assert_permissionless_requires_immediate(err);
}

#[test]
fn update_contract_config_rejects_deferred_while_permissionless() {
    let (mut deps, env) = setup_instantiated();
    update_liquidation_config(
        &mut deps,
        env.clone(),
        None,
        Some(LiquidationAccess::Permissionless),
        Some(BadDebtLossAllocation::ImmediateLiquidityIndexHaircut),
    )
    .expect("permissionless + immediate");

    let err = update_liquidation_config(
        &mut deps,
        env,
        None,
        None,
        Some(BadDebtLossAllocation::DeferredToDeficit),
    )
    .unwrap_err();
    assert_permissionless_requires_immediate(err);
}

#[test]
fn update_contract_config_permissionless_after_immediate_two_messages() {
    let (mut deps, env) = setup_instantiated();
    update_liquidation_config(
        &mut deps,
        env.clone(),
        None,
        None,
        Some(BadDebtLossAllocation::ImmediateLiquidityIndexHaircut),
    )
    .expect("immediate first under liquidator_only");

    update_liquidation_config(
        &mut deps,
        env,
        None,
        Some(LiquidationAccess::Permissionless),
        None,
    )
    .expect("permissionless after immediate");

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(
        contract.liquidation_access,
        LiquidationAccess::Permissionless
    );
}

#[test]
fn update_contract_config_liquidator_only_and_deferred_in_one_message_from_permissionless() {
    let (mut deps, env) = setup_instantiated();
    update_liquidation_config(
        &mut deps,
        env.clone(),
        None,
        Some(LiquidationAccess::Permissionless),
        Some(BadDebtLossAllocation::ImmediateLiquidityIndexHaircut),
    )
    .expect("permissionless + immediate");

    update_liquidation_config(
        &mut deps,
        env,
        None,
        Some(LiquidationAccess::LiquidatorOnly),
        Some(BadDebtLossAllocation::DeferredToDeficit),
    )
    .expect("one message can restore liquidator_only + deferred");

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(
        contract.liquidation_access,
        LiquidationAccess::LiquidatorOnly
    );
    assert_eq!(
        contract.bad_debt_loss_allocation,
        BadDebtLossAllocation::DeferredToDeficit
    );
}

#[test]
fn update_contract_config_liquidator_only_then_deferred_two_messages() {
    let (mut deps, env) = setup_instantiated();
    update_liquidation_config(
        &mut deps,
        env.clone(),
        None,
        Some(LiquidationAccess::Permissionless),
        Some(BadDebtLossAllocation::ImmediateLiquidityIndexHaircut),
    )
    .expect("permissionless + immediate");

    update_liquidation_config(
        &mut deps,
        env.clone(),
        None,
        Some(LiquidationAccess::LiquidatorOnly),
        None,
    )
    .expect("liquidator_only first while still immediate");

    update_liquidation_config(
        &mut deps,
        env,
        None,
        None,
        Some(BadDebtLossAllocation::DeferredToDeficit),
    )
    .expect("deferred after liquidator_only");

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(
        contract.bad_debt_loss_allocation,
        BadDebtLossAllocation::DeferredToDeficit
    );
}

#[test]
fn update_contract_config_rejects_permissionless_while_deficit_positive() {
    let (mut deps, env) = setup_instantiated();
    update_liquidation_config(
        &mut deps,
        env.clone(),
        None,
        None,
        Some(BadDebtLossAllocation::ImmediateLiquidityIndexHaircut),
    )
    .expect("immediate under liquidator_only");

    let mut r = get_reserve_state_v1(deps.as_ref().storage).unwrap();
    r.deficit_underlying = 1;
    set_reserve_state_v1(deps.as_mut().storage, &r).unwrap();

    let err = update_liquidation_config(
        &mut deps,
        env,
        None,
        Some(LiquidationAccess::Permissionless),
        None,
    )
    .unwrap_err();
    match &err {
        ContractError::IllegalArgumentError { message } => {
            assert!(
                message.contains("permissionless") && message.contains("deficit_underlying"),
                "message: {}",
                message
            );
        }
        _ => panic!("expected IllegalArgumentError, got {:?}", err),
    }
}

#[test]
fn update_contract_config_fails_max_liquidation_staleness_exceeds_maximum() {
    let (mut deps, env) = setup_instantiated();

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: Some(MAX_ALLOWED_LIQUIDATION_STALENESS_SECONDS + 1),
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .unwrap_err();

    match &err {
        ContractError::IllegalArgumentError { message } => {
            assert!(message.contains("max_liquidation_staleness_seconds exceeds maximum"));
        }
        _ => panic!("expected IllegalArgumentError, got {:?}", err),
    }
}

// --- bad_debt_loss_allocation (deficit must be zero to change mode) ---

#[test]
fn update_contract_config_sets_bad_debt_loss_allocation() {
    let (mut deps, env) = setup_instantiated();
    let c0 = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(
        c0.bad_debt_loss_allocation,
        BadDebtLossAllocation::DeferredToDeficit
    );

    execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Some(BadDebtLossAllocation::ImmediateLiquidityIndexHaircut),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .expect("update bad_debt_loss_allocation");

    let c = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(
        c.bad_debt_loss_allocation,
        BadDebtLossAllocation::ImmediateLiquidityIndexHaircut
    );
}

#[test]
fn update_contract_config_rejects_bad_debt_allocation_change_when_deficit_positive() {
    let (mut deps, env) = setup_instantiated();
    let mut r = get_reserve_state_v1(deps.as_ref().storage).unwrap();
    r.deficit_underlying = 1;
    set_reserve_state_v1(deps.as_mut().storage, &r).unwrap();

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Some(BadDebtLossAllocation::ImmediateLiquidityIndexHaircut),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .unwrap_err();
    match &err {
        ContractError::IllegalArgumentError { message } => {
            assert!(
                message.contains("bad_debt_loss_allocation")
                    && message.contains("deficit_underlying"),
                "{}",
                message
            );
        }
        _ => panic!("expected IllegalArgumentError, got {:?}", err),
    }
}

#[test]
fn update_contract_config_allows_other_fields_when_deficit_positive() {
    let (mut deps, env) = setup_instantiated();
    let mut r = get_reserve_state_v1(deps.as_ref().storage).unwrap();
    r.deficit_underlying = 1;
    set_reserve_state_v1(deps.as_mut().storage, &r).unwrap();

    execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: Some(Decimal256::from_str("0.79").unwrap()),
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: None,
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .expect("margin_rate update with deficit");

    let c = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(c.margin_rate, Decimal256::from_str("0.79").unwrap());
}

#[test]
fn update_contract_config_allows_redundant_bad_debt_allocation_when_deficit_positive() {
    let (mut deps, env) = setup_instantiated();
    let mut r = get_reserve_state_v1(deps.as_ref().storage).unwrap();
    r.deficit_underlying = 1;
    set_reserve_state_v1(deps.as_mut().storage, &r).unwrap();

    execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Some(BadDebtLossAllocation::DeferredToDeficit),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .expect("no-op bad_debt_loss_allocation with deficit");
}

// --- Other UpdateContractConfig ---

#[test]
fn update_contract_config_succeeds_multiple_fields() {
    let (mut deps, env) = setup_instantiated();

    execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: Some(Decimal256::from_str("0.75").unwrap()),
            liquidation_rate: Some(Decimal256::from_str("0.92").unwrap()),
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: Some(Uint128::new(50)),
            max_borrower_collateral_types: Some(3),
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .expect("update_contract_config should succeed");

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(contract.margin_rate, Decimal256::from_str("0.75").unwrap());
    assert_eq!(
        contract.liquidation_rate,
        Decimal256::from_str("0.92").unwrap()
    );
    assert_eq!(contract.min_borrow, Uint128::new(50));
    assert_eq!(contract.max_borrower_collateral_types, 3);
}

#[test]
fn update_contract_config_succeeds_price_oracle() {
    let (mut deps, env) = setup_instantiated();

    execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: Some(ORACLE_ALT.to_string()),
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .expect("update_contract_config should succeed");

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(contract.price_oracle_address.as_str(), ORACLE_ALT);
}

#[test]
fn update_contract_config_emits_action() {
    let (mut deps, env) = setup_instantiated();

    let res = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: Some(Uint128::new(10)),
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .expect("update_contract_config should succeed");

    let result_contract_state = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(
        res,
        Response::new()
            .add_attribute(ATTRIBUTE_ACTION_NAME, ACTION)
            .add_attribute(
                ATTRIBUTE_CONTRACT_STATE_JSON,
                serde_json::to_string(&result_contract_state).unwrap()
            )
    )
}

#[test]
fn update_contract_config_fails_for_owner() {
    let (mut deps, env) = setup_instantiated();

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(OWNER), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: Some(Uint128::new(10)),
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .unwrap_err();

    assert!(matches!(
        err,
        ContractError::NotAuthorizedError { message } if message == ASSERT_CUSTODIAN_ERR
    ));
}

#[test]
fn update_contract_config_fails_for_non_custodian_user() {
    let (mut deps, env) = setup_instantiated();

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(SOME_USER), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: Some(Uint128::new(10)),
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .unwrap_err();

    assert!(matches!(
        err,
        ContractError::NotAuthorizedError { message } if message == ASSERT_CUSTODIAN_ERR
    ));
}

#[test]
fn update_contract_config_fails_with_funds() {
    let (mut deps, env) = setup_instantiated();

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[coin(1, "uylds.fcc")]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: Some(Uint128::new(10)),
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .unwrap_err();

    match &err {
        ContractError::InvalidFundsError { .. } => {}
        _ => panic!("expected InvalidFundsError, got {:?}", err),
    }
}

#[test]
fn update_contract_config_fails_no_fields() {
    let (mut deps, env) = setup_instantiated();

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .unwrap_err();

    match &err {
        ContractError::IllegalArgumentError { message } => {
            assert!(message.contains("At least one config field must be provided"));
        }
        _ => panic!("expected IllegalArgumentError, got {:?}", err),
    }
}

#[test]
fn update_contract_config_fails_margin_not_less_than_liquidation() {
    let (mut deps, env) = setup_instantiated();

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: Some(Decimal256::from_str("0.90").unwrap()),
            liquidation_rate: Some(Decimal256::from_str("0.90").unwrap()),
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .unwrap_err();

    match &err {
        ContractError::IllegalArgumentError { message } => {
            assert!(message.contains("margin_rate must be less than liquidation_rate"));
        }
        _ => panic!("expected IllegalArgumentError, got {:?}", err),
    }
}

#[test]
fn update_contract_config_fails_when_liquidation_rate_is_greater_than_one() {
    let (mut deps, env) = setup_instantiated();
    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: Some(Decimal256::from_str("1.000001").unwrap()),
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .unwrap_err();

    match &err {
        ContractError::IllegalArgumentError { message } => {
            assert!(
                message.contains("liquidation_rate must be less than or equal to 1"),
                "expected message about liquidation_rate increase, got: {}",
                message
            );
        }
        _ => panic!("expected IllegalArgumentError, got {:?}", err),
    }
}

#[test]
fn update_contract_config_fails_liquidation_rate_decrease() {
    let (mut deps, env) = setup_instantiated();
    // Default liquidation_rate is 0.90; decreasing would make more positions liquidatable.

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: Some(Decimal256::from_str("0.88").unwrap()),
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .unwrap_err();

    match &err {
        ContractError::IllegalArgumentError { message } => {
            assert!(
                message.contains("liquidation_rate may only be increased"),
                "expected message about liquidation_rate increase, got: {}",
                message
            );
        }
        _ => panic!("expected IllegalArgumentError, got {:?}", err),
    }
}

#[test]
fn update_contract_config_succeeds_liquidation_rate_increase() {
    let (mut deps, env) = setup_instantiated();

    execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: Some(Decimal256::from_str("0.95").unwrap()),
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .expect("increasing liquidation_rate should succeed");

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(
        contract.liquidation_rate,
        Decimal256::from_str("0.95").unwrap()
    );
}

#[test]
fn update_contract_config_succeeds_commit_market_id_set() {
    let (mut deps, env) = setup_instantiated();

    assert!(get_contract_state_v1(deps.as_ref().storage)
        .unwrap()
        .commit_market_id
        .is_none());

    execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: Some(1),
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .expect("set commit_market_id should succeed");

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(contract.commit_market_id, Some(1));
}

/// `commit_market_id` is only updated when the field is included with an integer; other config
/// patches must not clear or overwrite it.
#[test]
fn update_contract_config_preserves_commit_market_id_when_not_patched() {
    let (mut deps, env) = setup_instantiated();

    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: Some(1),
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .expect("set commit_market_id should succeed");

    execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: Some(Uint128::new(99)),
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .expect("patch min_lend only should succeed");

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(contract.commit_market_id, Some(1));
    assert_eq!(contract.min_lend, Uint128::new(99));
}

#[test]
fn update_contract_config_fails_bonus_not_gt_one() {
    let (mut deps, env) = setup_instantiated();

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: Some(Decimal256::one()),
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .unwrap_err();

    match &err {
        ContractError::IllegalArgumentError { message } => {
            assert!(message.contains("liquidation_bonus_rate must be greater than 1"));
        }
        _ => panic!("expected IllegalArgumentError, got {:?}", err),
    }
}

#[test]
fn update_contract_config_fails_min_lend_zero() {
    let (mut deps, env) = setup_instantiated();

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: Some(Uint128::zero()),
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .unwrap_err();

    match &err {
        ContractError::IllegalArgumentError { message } => {
            assert!(message.contains("min_lend must be at least 1"));
        }
        _ => panic!("expected IllegalArgumentError, got {:?}", err),
    }
}

#[test]
fn update_contract_config_fails_max_borrower_collateral_types_zero() {
    let (mut deps, env) = setup_instantiated();

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: Some(0),
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .unwrap_err();

    match &err {
        ContractError::IllegalArgumentError { message } => {
            assert!(message.contains("max_borrower_collateral_types must be at least 1"));
        }
        _ => panic!("expected IllegalArgumentError, got {:?}", err),
    }
}

#[test]
fn update_contract_config_fails_empty_price_oracle() {
    let (mut deps, env) = setup_instantiated();

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: Some("   ".to_string()),
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .unwrap_err();

    match &err {
        ContractError::IllegalArgumentError { message } => {
            assert!(message.contains("price_oracle_address cannot be empty"));
        }
        _ => panic!("expected IllegalArgumentError, got {:?}", err),
    }
}

#[test]
fn update_contract_config_transfers_custodian() {
    let (mut deps, env) = setup_instantiated();

    // Onyl the existing custodian can transfer custodianship to a different account:
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: Some(NEW_CUSTODIAN.to_owned()),
            liquidator: None,
            liquidators: None,
        },
    )
    .unwrap();

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(contract.custodian, Some(Addr::unchecked(NEW_CUSTODIAN)));
}

#[test]
fn update_contract_config_old_custodian_denied_after_transfer() {
    let (mut deps, env) = setup_instantiated();

    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: Some(NEW_CUSTODIAN.to_owned()),
            liquidator: None,
            liquidators: None,
        },
    )
    .unwrap();

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: Some(Uint128::new(10)),
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .unwrap_err();

    assert!(matches!(
        err,
        ContractError::NotAuthorizedError { message } if message == ASSERT_CUSTODIAN_ERR
    ));
}

#[test]
fn update_contract_config_new_custodian_succeeds_after_transfer() {
    let (mut deps, env) = setup_instantiated();

    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: Some(NEW_CUSTODIAN.to_owned()),
            liquidator: None,
            liquidators: None,
        },
    )
    .unwrap();

    // Try an update after the transfer with the new custodian:
    execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(NEW_CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: Some(Uint128::new(10)),
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .unwrap();

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(contract.min_lend, Uint128::new(10));
}

#[test]
fn update_contract_config_owner_cannot_transfer_custodian() {
    let (mut deps, env) = setup_instantiated();

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(OWNER), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: Some(NEW_CUSTODIAN.to_owned()),
            liquidator: None,
            liquidators: None,
        },
    )
    .unwrap_err();

    assert!(matches!(
        err,
        ContractError::NotAuthorizedError { message } if message == ASSERT_CUSTODIAN_ERR
    ));

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(contract.custodian, Some(Addr::unchecked(CUSTODIAN)));
}

#[test]
fn update_contract_config_custodian_only_field_succeeds() {
    let (mut deps, env) = setup_instantiated();

    let res = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: Some(NEW_CUSTODIAN.to_owned()),
            liquidator: None,
            liquidators: None,
        },
    )
    .unwrap();

    assert_eq!(res.attributes[0].key, ATTRIBUTE_ACTION_NAME);
    assert_eq!(res.attributes[0].value, ACTION);
    assert!(
        res.attributes
            .iter()
            .any(|a| a.key == ATTRIBUTE_CONTRACT_STATE_JSON),
        "expected contract state JSON attribute"
    );
}

#[test]
fn update_contract_config_rejects_invalid_custodian() {
    let (mut deps, env) = setup_instantiated();

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: Some("not_a_valid_address".to_owned()),
            liquidator: None,
            liquidators: None,
        },
    )
    .unwrap_err();

    assert!(matches!(err, ContractError::Std(_)));

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(contract.custodian, Some(Addr::unchecked(CUSTODIAN)));
}

#[test]
fn transferred_custodian_gates_set_operational_state() {
    let (mut deps, env) = setup_instantiated();

    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: Some(NEW_CUSTODIAN.to_owned()),
            liquidator: None,
            liquidators: None,
        },
    )
    .expect("custodian transfer");

    let err = execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::SetOperationalState {
            state: OperationalState::Frozen,
        },
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ContractError::NotAuthorizedError { message } if message == ASSERT_PERMISSION_ERR
    ));

    execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(NEW_CUSTODIAN), &[]),
        ExecuteMsg::SetOperationalState {
            state: OperationalState::Frozen,
        },
    )
    .unwrap();

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(contract.operational_state, OperationalState::Frozen);
}

#[test]
fn update_contract_config_trims_custodian_whitespace() {
    let (mut deps, env) = setup_instantiated();

    execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: Some(format!("  {NEW_CUSTODIAN}  ")),
            liquidator: None,
            liquidators: None,
        },
    )
    .unwrap();

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(contract.custodian, Some(Addr::unchecked(NEW_CUSTODIAN)));
}

#[test]
fn update_contract_config_custodian_updates_liquidator() {
    let (mut deps, env) = setup_instantiated();

    execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: Some(NEW_CUSTODIAN.to_owned()),
            liquidators: None,
        },
    )
    .expect("custodian may update liquidator");

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert!(contract.liquidator.is_none());
    assert_eq!(contract.liquidators, vec![Addr::unchecked(NEW_CUSTODIAN)]);
}

#[test]
fn update_contract_config_owner_cannot_update_liquidator() {
    let (mut deps, env) = setup_instantiated();

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(OWNER), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: Some(NEW_CUSTODIAN.to_owned()),
            liquidators: None,
        },
    )
    .unwrap_err();

    assert!(matches!(
        err,
        ContractError::NotAuthorizedError { message } if message == ASSERT_CUSTODIAN_ERR
    ));

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert!(contract.liquidator.is_none());
    assert_eq!(contract.liquidators, vec![Addr::unchecked(LIQUIDATOR)]);
}

#[test]
fn update_contract_config_non_custodian_cannot_update_liquidator() {
    let (mut deps, env) = setup_instantiated();

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(SOME_USER), &[]),
        ExecuteMsg::UpdateContractConfig {
            margin_rate: None,
            liquidation_rate: None,
            liquidation_bonus_rate: None,
            price_oracle_address: None,
            min_lend: None,
            min_borrow: None,
            max_borrower_collateral_types: None,
            max_liquidation_staleness_seconds: None,
            liquidation_access: None,
            commit_market_id: None,
            bad_debt_loss_allocation: Default::default(),
            custodian: None,
            liquidator: Some(NEW_CUSTODIAN.to_owned()),
            liquidators: None,
        },
    )
    .unwrap_err();

    assert!(matches!(
        err,
        ContractError::NotAuthorizedError { message } if message == ASSERT_CUSTODIAN_ERR
    ));

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert!(contract.liquidator.is_none());
    assert_eq!(contract.liquidators, vec![Addr::unchecked(LIQUIDATOR)]);
}

fn liquidator_config_msg(
    margin_rate: Option<Decimal256>,
    liquidator: Option<String>,
    liquidators: Option<Vec<String>>,
) -> ExecuteMsg {
    ExecuteMsg::UpdateContractConfig {
        margin_rate,
        liquidation_rate: None,
        liquidation_bonus_rate: None,
        price_oracle_address: None,
        min_lend: None,
        min_borrow: None,
        max_borrower_collateral_types: None,
        max_liquidation_staleness_seconds: None,
        liquidation_access: None,
        commit_market_id: None,
        bad_debt_loss_allocation: Default::default(),
        custodian: None,
        liquidator,
        liquidators,
    }
}

fn lower_margin() -> Decimal256 {
    Decimal256::from_str("0.70").unwrap()
}

fn assert_config_unchanged(
    deps: &OwnedDeps<MemoryStorage, MockApi, provwasm_mocks::MockProvenanceQuerier>,
) {
    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert!(contract.liquidator.is_none());
    assert_eq!(contract.liquidators, vec![Addr::unchecked(LIQUIDATOR)]);
    assert_eq!(contract.margin_rate, Decimal256::from_str("0.80").unwrap());
}

#[test]
fn update_contract_config_liquidators_replaces_list_and_get_state_keeps_order() {
    let (mut deps, env) = setup_instantiated();
    let submitted = vec![format!("  {SOME_USER}  "), LIQUIDATOR.to_owned()];

    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        liquidator_config_msg(None, None, Some(submitted)),
    )
    .expect("custodian may replace the liquidator list");

    let bin = query(deps.as_ref(), env, QueryMsg::GetState {}).expect("GetState");
    let state: StateResponseV1 = from_json(bin).unwrap();
    assert!(state.contract.liquidator.is_none());
    assert_eq!(
        state.contract.liquidators,
        vec![Addr::unchecked(SOME_USER), Addr::unchecked(LIQUIDATOR)]
    );
}

#[test]
fn update_contract_config_liquidator_alone_replaces_list_with_one_address() {
    let (mut deps, env) = setup_instantiated();

    execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        liquidator_config_msg(None, Some(format!("  {NEW_CUSTODIAN}  ")), None),
    )
    .expect("single liquidator replaces the list");

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert!(contract.liquidator.is_none());
    assert_eq!(contract.liquidators, vec![Addr::unchecked(NEW_CUSTODIAN)]);
}

#[test]
fn update_contract_config_omitting_liquidator_fields_leaves_list_unchanged() {
    let (mut deps, env) = setup_instantiated();

    execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        liquidator_config_msg(Some(lower_margin()), None, None),
    )
    .expect("other fields still update");

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert_eq!(contract.margin_rate, lower_margin());
    assert!(contract.liquidator.is_none());
    assert_eq!(contract.liquidators, vec![Addr::unchecked(LIQUIDATOR)]);
}

#[test]
fn update_contract_config_rejects_liquidator_and_liquidators_together() {
    let (mut deps, env) = setup_instantiated();

    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        liquidator_config_msg(
            Some(lower_margin()),
            Some(NEW_CUSTODIAN.to_owned()),
            Some(vec![SOME_USER.to_owned()]),
        ),
    )
    .unwrap_err();

    assert!(matches!(
        err,
        ContractError::IllegalArgumentError { message }
            if message == "set liquidator or liquidators, not both"
    ));
    assert_config_unchanged(&deps);
}

#[test]
fn update_contract_config_rejects_empty_duplicate_invalid_and_oversized_lists() {
    let cases: Vec<(Vec<String>, &str)> = vec![
        (vec![], "liquidators cannot be empty"),
        (
            vec![LIQUIDATOR.to_owned(), format!("  {LIQUIDATOR}  ")],
            "duplicate liquidator",
        ),
        (vec!["   ".to_owned()], "liquidator address cannot be empty"),
        (vec!["not_a_valid_address".to_owned()], "invalid"),
    ];

    for (list, expected) in cases {
        let (mut deps, env) = setup_instantiated();
        let err = execute(
            deps.as_mut(),
            env,
            message_info(&Addr::unchecked(CUSTODIAN), &[]),
            liquidator_config_msg(Some(lower_margin()), None, Some(list)),
        )
        .unwrap_err();
        match err {
            ContractError::IllegalArgumentError { message } if expected == "invalid" => {
                assert!(!message.is_empty());
            }
            ContractError::IllegalArgumentError { message } => assert_eq!(message, expected),
            other => panic!("expected IllegalArgumentError, got {:?}", other),
        }
        assert_config_unchanged(&deps);
    }

    let (mut deps, env) = setup_instantiated();
    let too_many: Vec<String> = (0..=MAX_LIQUIDATORS)
        .map(|i| deps.api.addr_make(&format!("liquidator-{i}")).to_string())
        .collect();
    assert_eq!(too_many.len(), MAX_LIQUIDATORS + 1);
    let err = execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        liquidator_config_msg(Some(lower_margin()), None, Some(too_many)),
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ContractError::IllegalArgumentError { message }
            if message == format!("no more than {MAX_LIQUIDATORS} liquidators allowed")
    ));
    assert_config_unchanged(&deps);
}

#[test]
fn update_contract_config_accepts_max_liquidators_in_submitted_order() {
    let (mut deps, env) = setup_instantiated();
    let addrs: Vec<Addr> = (0..MAX_LIQUIDATORS)
        .map(|i| deps.api.addr_make(&format!("liquidator-{i}")))
        .collect();
    let submitted: Vec<String> = addrs.iter().rev().map(|addr| addr.to_string()).collect();

    execute(
        deps.as_mut(),
        env,
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        liquidator_config_msg(None, None, Some(submitted.clone())),
    )
    .expect("ten liquidators are allowed");

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    assert!(contract.liquidator.is_none());
    assert_eq!(
        contract
            .liquidators
            .iter()
            .map(|addr| addr.to_string())
            .collect::<Vec<_>>(),
        submitted
    );
}

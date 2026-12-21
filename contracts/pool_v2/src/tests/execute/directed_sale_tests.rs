//! Directed collateral sales: one offer per borrower, filled by a subset `Liquidate`.

use crate::constants::{
    ATTRIBUTE_ACTION_NAME, ATTRIBUTE_APPLIED_JSON, ATTRIBUTE_DIRECTED_SALE, ATTRIBUTE_EXPIRES_AT,
    ATTRIBUTE_SWEPT_COLLATERAL_JSON, ATTRIBUTE_VERSION, DIRECTED_SALE_MAX_LIFETIME_SECONDS,
};
use crate::contract::{execute, query};
use crate::execute::adjust_directed_collateral_sale::ACTION;
use crate::execute::liquidate::{ASSERT_LIQUIDATOR_ERR, ASSERT_OWNER_UNPRICEABLE_ERR};
use crate::instantiate::instantiate_contract;
use crate::model::error::ContractError;
use crate::model::{
    BadDebtLossAllocation, BorrowerPositionResponseV1, CollateralAssetV1, Denom,
    DirectedSaleOfferV1, LiquidationAccess, RateParamsV1,
    DEFAULT_MAX_LIQUIDATION_STALENESS_SECONDS,
};
use crate::msg::{ExecuteMsg, InstantiateMsg, QueryMsg, RepoTokenConfig};
use crate::storage::{
    get_borrower_collateral, get_directed_sale_offer, get_directed_sale_version,
    get_reserve_state_v1, get_scaled_borrow, set_directed_sale_offer, set_directed_sale_version,
};
use crate::tests::fixtures::{oracle_price_expired_for, stale_oracle_price};
use crate::tests::query::common::{CUSTODIAN, OWNER};
use crate::utils::{scaled_to_underlying_borrow, scaled_to_underlying_borrow_ceil};
use cosmwasm_std::testing::{message_info, mock_env, MockApi};
use cosmwasm_std::{
    coin, coins, from_json, to_json_binary, Addr, BankMsg, ContractResult, CosmosMsg, Decimal256,
    Env, Int128, MemoryStorage, OwnedDeps, QuerierResult, SystemError, SystemResult, Timestamp,
    Uint128, Uint256, WasmQuery,
};
use democratized_prime_lib::price_oracle::model::{AssetPriceResponseV1, PriceMapResponse};
use democratized_prime_lib::price_oracle::msg::query::QueryMsg as PriceOracleQueryMsg;
use provwasm_mocks::mock_provenance_dependencies;
use std::collections::{BTreeMap, HashMap};
use std::convert::TryFrom;
use std::str::FromStr;

const BORROWER: &str = "tp1q8n4v4m0hm8v0a7n697nwtpzhfsz3f4d40lnsu";
const OTHER: &str = "tp1tkn2dwfkx7pmjr2rtgqhtrudsv7h8w2tj6eesv";
const LENDING_DENOM: &str = "uylds.fcc";
const REPO_TOKEN_CW20: &str = "tp1a07pq74jt05vfmjgk9ksdfkwakzk3cx78xx6sz";
const ORACLE: &str = "tp1kzcmgmx0qmc37tcpxj32ftakfs2upm49xngh7m";
const COLLATERAL_DENOM: &str = "nbtc.figure.se";
const UNRELIABLE_COLLATERAL: &str = "neth.figure.se";

fn default_instantiate_msg() -> InstantiateMsg {
    InstantiateMsg {
        contract_name: "pool-v2-directed-sale".to_string(),
        description: "Test pool v2".to_string(),
        repo_token: RepoTokenConfig::Existing {
            repo_token_cw20_contract_address: REPO_TOKEN_CW20.to_string(),
        },
        lending_denom: Denom::new(LENDING_DENOM, 6u32),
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
        max_liquidation_staleness_seconds: DEFAULT_MAX_LIQUIDATION_STALENESS_SECONDS,
        margin_rate: Decimal256::from_str("0.80").unwrap(),
        liquidation_rate: Decimal256::from_str("0.90").unwrap(),
        liquidation_bonus_rate: Decimal256::from_ratio(102u128, 100u128),
        min_lend: Uint128::new(1),
        min_borrow: Uint128::new(1),
        supported_collateral_assets: vec![
            CollateralAssetV1 {
                asset_id: COLLATERAL_DENOM.to_string(),
                haircut: Some(Decimal256::percent(80)),
            },
            CollateralAssetV1 {
                asset_id: UNRELIABLE_COLLATERAL.to_string(),
                haircut: Some(Decimal256::percent(80)),
            },
        ],
        commit_market_id: None,
        bad_debt_loss_allocation: Default::default(),
        custodian: CUSTODIAN.to_owned(),
        liquidator: Some(OWNER.to_owned()),
        liquidators: None,
        liquidation_access: Default::default(),
    }
}

fn price_entry(price: &str) -> AssetPriceResponseV1 {
    AssetPriceResponseV1::new(Decimal256::from_str(price).unwrap(), 0, u64::MAX)
}

fn collateral_price_entry(display_usd: &str, precision: u32) -> AssetPriceResponseV1 {
    let mut entry =
        AssetPriceResponseV1::new(Decimal256::from_str(display_usd).unwrap(), 0, u64::MAX);
    entry.precision = precision;
    entry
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

fn prices_with_collateral(collateral_price: &str) -> PriceMapResponse {
    let mut prices = HashMap::new();
    prices.insert(LENDING_DENOM.to_string(), price_entry("1.0"));
    prices.insert(COLLATERAL_DENOM.to_string(), price_entry(collateral_price));
    prices
}

type Deps = OwnedDeps<MemoryStorage, MockApi, provwasm_mocks::MockProvenanceQuerier>;

/// Collateral 1000, haircut 80%. Price 1.0 → healthy (LTV 75% at debt 600).
/// Price 0.88 → unhealthy (LTV ~85%). Price 0.83 → liquidatable (LTV ~90%).
fn setup_borrower(debt: u128, collateral_price: &str) -> (Deps, Env) {
    let mut deps = mock_provenance_dependencies();
    deps.api = deps.api.with_prefix("tp");
    let env = mock_env();
    instantiate_contract(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(OWNER), &[]),
        default_instantiate_msg(),
    )
    .expect("instantiate");
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(OWNER), &[coin(1_000_000, LENDING_DENOM)]),
        ExecuteMsg::Lend {},
    )
    .expect("lend");
    set_oracle_prices(&mut deps.querier, prices_with_collateral("1.0"));
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(BORROWER), &[coin(1000, COLLATERAL_DENOM)]),
        ExecuteMsg::AddCollateral {},
    )
    .expect("add_collateral");
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(BORROWER), &[]),
        ExecuteMsg::Borrow {
            amount: Uint128::new(debt),
        },
    )
    .expect("borrow");
    if collateral_price != "1.0" {
        set_oracle_prices(&mut deps.querier, prices_with_collateral(collateral_price));
    }
    (deps, env)
}

fn setup_healthy_borrower() -> (Deps, Env) {
    setup_borrower(600, "1.0")
}

fn setup_unhealthy_borrower() -> (Deps, Env) {
    setup_borrower(600, "0.88")
}

fn setup_liquidatable_borrower() -> (Deps, Env) {
    setup_borrower(600, "0.83")
}

fn seize(amount: u128) -> BTreeMap<String, Uint128> {
    let mut m = BTreeMap::new();
    m.insert(COLLATERAL_DENOM.to_string(), Uint128::new(amount));
    m
}

fn future(env: &Env) -> Timestamp {
    env.block.time.plus_seconds(3_600)
}

fn delta(amount: i128) -> BTreeMap<String, Int128> {
    let mut m = BTreeMap::new();
    m.insert(COLLATERAL_DENOM.to_string(), Int128::from(amount));
    m
}

fn next_version(deps: &Deps, sender: &str) -> u64 {
    get_directed_sale_version(deps.as_ref().storage, sender).unwrap() + 1
}

fn adjust(
    deps: &mut Deps,
    env: &Env,
    sender: &str,
    adjustments: BTreeMap<String, Int128>,
    expires_at: Timestamp,
) -> Result<cosmwasm_std::Response, ContractError> {
    let version = next_version(deps, sender);
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(sender), &[]),
        ExecuteMsg::AdjustDirectedCollateralSale {
            adjustments,
            expires_at,
            version,
        },
    )
}

fn set_offer(
    deps: &mut Deps,
    env: &Env,
    sender: &str,
    collateral: BTreeMap<String, Uint128>,
    expires_at: Timestamp,
) -> Result<cosmwasm_std::Response, ContractError> {
    let adjustments = collateral
        .into_iter()
        .map(|(k, v)| (k, Int128::from(v.u128() as i128)))
        .collect();
    adjust(deps, env, sender, adjustments, expires_at)
}

fn repay(
    deps: &mut Deps,
    env: &Env,
    amount: u128,
) -> Result<cosmwasm_std::Response, ContractError> {
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(BORROWER), &[coin(amount, LENDING_DENOM)]),
        ExecuteMsg::Repay {},
    )
}

fn borrow_more(
    deps: &mut Deps,
    env: &Env,
    amount: u128,
) -> Result<cosmwasm_std::Response, ContractError> {
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(BORROWER), &[]),
        ExecuteMsg::Borrow {
            amount: Uint128::new(amount),
        },
    )
}

fn liquidate(
    deps: &mut Deps,
    env: &Env,
    sender: &str,
    repay: u128,
    collateral_to_seize: BTreeMap<String, Uint128>,
) -> Result<cosmwasm_std::Response, ContractError> {
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(sender), &[coin(repay, LENDING_DENOM)]),
        ExecuteMsg::Liquidate {
            borrower: BORROWER.to_string(),
            collateral_to_seize,
        },
    )
}

fn position(deps: &Deps, env: &Env) -> BorrowerPositionResponseV1 {
    let bin = query(
        deps.as_ref(),
        env.clone(),
        QueryMsg::GetBorrowerPosition {
            address: BORROWER.to_string(),
        },
    )
    .expect("query");
    from_json(bin).unwrap()
}

fn attr<'a>(res: &'a cosmwasm_std::Response, key: &str) -> &'a str {
    res.attributes
        .iter()
        .find(|a| a.key == key)
        .unwrap_or_else(|| panic!("missing attribute {}", key))
        .value
        .as_str()
}

fn set_liquidation_access(deps: &mut Deps, env: &Env, access: LiquidationAccess) {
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
            liquidation_access: Some(access),
            commit_market_id: None,
            bad_debt_loss_allocation: match access {
                LiquidationAccess::Permissionless => {
                    Some(BadDebtLossAllocation::ImmediateLiquidityIndexHaircut)
                }
                LiquidationAccess::LiquidatorOnly => None,
            },
            custodian: None,
            liquidator: None,
            liquidators: None,
        },
    )
    .expect("set liquidation_access");
}

fn illegal_contains(err: ContractError, needle: &str) {
    match err {
        ContractError::IllegalArgumentError { message } => {
            assert!(message.contains(needle), "message: {}", message);
        }
        other => panic!("expected IllegalArgumentError, got {:?}", other),
    }
}

fn not_found_contains(err: ContractError, needle: &str) {
    match err {
        ContractError::NotFoundError { message } => {
            assert!(message.contains(needle), "message: {}", message);
        }
        other => panic!("expected NotFoundError, got {:?}", other),
    }
}

fn store_expired_offer(deps: &mut Deps, env: &Env, amounts: BTreeMap<String, Uint128>) {
    store_expired_offer_at(deps, env.block.time, amounts);
}

fn store_expired_offer_past(deps: &mut Deps, env: &Env, amounts: BTreeMap<String, Uint128>) {
    store_expired_offer_at(deps, env.block.time.minus_seconds(3_600), amounts);
}

fn store_expired_offer_at(
    deps: &mut Deps,
    expires_at: Timestamp,
    amounts: BTreeMap<String, Uint128>,
) {
    set_directed_sale_offer(
        deps.as_mut().storage,
        BORROWER,
        &DirectedSaleOfferV1 {
            amounts,
            expires_at,
        },
    )
    .unwrap();
}

fn cancel_single_zero(
    deps: &mut Deps,
    env: &Env,
    sender: &str,
    asset_id: &str,
) -> Result<cosmwasm_std::Response, ContractError> {
    let mut zeros = BTreeMap::new();
    zeros.insert(asset_id.to_string(), Int128::zero());
    adjust(deps, env, sender, zeros, Timestamp::from_nanos(0))
}

fn adjust_with_version(
    deps: &mut Deps,
    env: &Env,
    sender: &str,
    adjustments: BTreeMap<String, Int128>,
    expires_at: Timestamp,
    version: u64,
) -> Result<cosmwasm_std::Response, ContractError> {
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(sender), &[]),
        ExecuteMsg::AdjustDirectedCollateralSale {
            adjustments,
            expires_at,
            version,
        },
    )
}

#[test]
fn o1_o2_o3_offer_increase_decrease_cancel() {
    let (mut deps, env) = setup_healthy_borrower();
    let exp = future(&env);
    let res = set_offer(&mut deps, &env, BORROWER, seize(400), exp).expect("increase");
    assert_eq!(attr(&res, ATTRIBUTE_ACTION_NAME), ACTION);
    assert_eq!(attr(&res, ATTRIBUTE_EXPIRES_AT), exp.nanos().to_string());
    assert_eq!(attr(&res, ATTRIBUTE_VERSION), "1");
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .expect("stored");
    assert_eq!(stored.amounts, seize(400));
    assert_eq!(stored.expires_at, exp);
    assert_eq!(position(&deps, &env).directed_sale_version, 1);

    let exp2 = env.block.time.plus_seconds(7_200);
    adjust(&mut deps, &env, BORROWER, delta(-200), exp2).expect("decrease");
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    assert_eq!(stored.amounts, seize(200));
    assert_eq!(stored.expires_at, exp, "decrease keeps the existing expiry");
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        2
    );

    let res = set_offer(
        &mut deps,
        &env,
        BORROWER,
        BTreeMap::new(),
        Timestamp::from_nanos(0),
    )
    .expect("cancel");
    assert_eq!(attr(&res, ATTRIBUTE_APPLIED_JSON), "{}");
    assert_eq!(attr(&res, ATTRIBUTE_EXPIRES_AT), "0");
    assert_eq!(attr(&res, ATTRIBUTE_VERSION), "3");
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
    assert_eq!(position(&deps, &env).directed_sale_version, 3);
}

#[test]
fn o4_other_addresses_cannot_mutate_the_borrower_offer() {
    let (mut deps, env) = setup_healthy_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(400), future(&env)).unwrap();
    for sender in [OTHER, OWNER, CUSTODIAN] {
        let err = set_offer(&mut deps, &env, sender, seize(400), future(&env)).unwrap_err();
        illegal_contains(err, "no debt");
        let err = set_offer(
            &mut deps,
            &env,
            sender,
            BTreeMap::new(),
            Timestamp::from_nanos(1),
        )
        .unwrap_err();
        not_found_contains(err, "directed sale offer");
        assert_eq!(
            get_directed_sale_offer(deps.as_ref().storage, BORROWER)
                .unwrap()
                .unwrap()
                .amounts,
            seize(400)
        );
    }
}

#[test]
fn o5_o6_set_rejects_invalid_offers_and_zero_map_cancels() {
    let (mut deps, env) = setup_healthy_borrower();
    let err = set_offer(&mut deps, &env, BORROWER, seize(1001), future(&env)).unwrap_err();
    illegal_contains(err, "Insufficient collateral");

    let mut unknown = BTreeMap::new();
    unknown.insert("no.such".to_string(), Uint128::new(1));
    let err = set_offer(&mut deps, &env, BORROWER, unknown, future(&env)).unwrap_err();
    illegal_contains(err, "Unsupported collateral");

    let err = set_offer(&mut deps, &env, BORROWER, seize(10), env.block.time).unwrap_err();
    illegal_contains(err, "expires_at");

    set_offer(&mut deps, &env, BORROWER, seize(10), future(&env)).unwrap();
    let mut zeros = BTreeMap::new();
    zeros.insert(COLLATERAL_DENOM.to_string(), Uint128::zero());
    set_offer(&mut deps, &env, BORROWER, zeros, Timestamp::from_nanos(1)).unwrap();
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
}

#[test]
fn increase_at_exactly_seven_days_is_stored() {
    let (mut deps, env) = setup_healthy_borrower();
    let exp = env
        .block
        .time
        .plus_seconds(DIRECTED_SALE_MAX_LIFETIME_SECONDS);
    set_offer(&mut deps, &env, BORROWER, seize(100), exp).expect("increase");
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .expect("stored");
    assert_eq!(stored.amounts, seize(100));
    assert_eq!(stored.expires_at, exp);
}

#[test]
fn increase_one_second_past_seven_days_is_rejected() {
    let (mut deps, env) = setup_healthy_borrower();
    let too_far = env
        .block
        .time
        .plus_seconds(DIRECTED_SALE_MAX_LIFETIME_SECONDS + 1);
    let err = set_offer(&mut deps, &env, BORROWER, seize(100), too_far).unwrap_err();
    match err {
        ContractError::IllegalArgumentError { message } => {
            assert!(message.contains("expires_at"), "message: {}", message);
            assert!(message.contains("7 days"), "message: {}", message);
        }
        other => panic!("expected IllegalArgumentError, got {:?}", other),
    }
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
}

#[test]
fn increase_at_block_time_or_zero_fails_the_future_check() {
    let (mut deps, env) = setup_healthy_borrower();
    for expires_at in [env.block.time, Timestamp::from_nanos(0)] {
        let err = set_offer(&mut deps, &env, BORROWER, seize(100), expires_at).unwrap_err();
        match err {
            ContractError::IllegalArgumentError { message } => {
                assert_eq!(message, "expires_at must be in the future");
            }
            other => panic!("expected IllegalArgumentError, got {:?}", other),
        }
    }
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
}

#[test]
fn legacy_offer_past_seven_days_keeps_deadline_on_decrease_then_increase_replaces_it() {
    let (mut deps, env) = setup_healthy_borrower();
    let legacy = env.block.time.plus_seconds(30 * 24 * 60 * 60);
    set_directed_sale_offer(
        deps.as_mut().storage,
        BORROWER,
        &DirectedSaleOfferV1 {
            amounts: seize(400),
            expires_at: legacy,
        },
    )
    .unwrap();

    adjust(
        &mut deps,
        &env,
        BORROWER,
        delta(-100),
        Timestamp::from_nanos(0),
    )
    .expect("decrease");
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .expect("stored");
    assert_eq!(stored.amounts, seize(300));
    assert_eq!(stored.expires_at, legacy);

    let seven = env
        .block
        .time
        .plus_seconds(DIRECTED_SALE_MAX_LIFETIME_SECONDS);
    adjust(&mut deps, &env, BORROWER, delta(100), seven).expect("increase");
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .expect("stored");
    assert_eq!(stored.amounts, seize(400));
    assert_eq!(stored.expires_at, seven);
}

#[test]
fn o6_borrower_with_collateral_and_no_debt_cannot_set() {
    let mut deps = mock_provenance_dependencies();
    deps.api = deps.api.with_prefix("tp");
    let env = mock_env();
    instantiate_contract(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(OWNER), &[]),
        default_instantiate_msg(),
    )
    .unwrap();
    set_oracle_prices(&mut deps.querier, prices_with_collateral("1.0"));
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(BORROWER), &[coin(1000, COLLATERAL_DENOM)]),
        ExecuteMsg::AddCollateral {},
    )
    .unwrap();
    let err = set_offer(&mut deps, &env, BORROWER, seize(10), future(&env)).unwrap_err();
    illegal_contains(err, "no debt");
}

#[test]
fn o7_paused_blocks_set_and_liquidate() {
    let (mut deps, env) = setup_healthy_borrower();
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::SetOperationalState {
            state: crate::model::OperationalState::Paused,
        },
    )
    .unwrap();
    let err = set_offer(&mut deps, &env, BORROWER, seize(10), future(&env)).unwrap_err();
    match err {
        ContractError::IllegalStateError { message } => {
            assert!(message.contains("paused"), "{}", message)
        }
        other => panic!("{:?}", other),
    }
    let err = liquidate(&mut deps, &env, OWNER, 450, seize(455)).unwrap_err();
    match err {
        ContractError::IllegalStateError { message } => {
            assert!(message.contains("paused"), "{}", message)
        }
        other => panic!("{:?}", other),
    }
}

#[test]
fn o8_frozen_allows_set_and_fill() {
    let (mut deps, env) = setup_healthy_borrower();
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(CUSTODIAN), &[]),
        ExecuteMsg::SetOperationalState {
            state: crate::model::OperationalState::Frozen,
        },
    )
    .unwrap();
    set_offer(&mut deps, &env, BORROWER, seize(455), future(&env)).unwrap();
    let res = liquidate(&mut deps, &env, OWNER, 450, seize(455)).expect("fill while frozen");
    assert_eq!(attr(&res, ATTRIBUTE_DIRECTED_SALE), "true");
}

#[test]
fn o9_query_returns_live_and_expired_offers() {
    let (mut deps, env) = setup_healthy_borrower();
    assert!(position(&deps, &env).directed_sale_offer.is_none());
    assert_eq!(position(&deps, &env).directed_sale_version, 0);
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(400), exp).unwrap();
    let got = position(&deps, &env).directed_sale_offer.unwrap();
    assert_eq!(got.amounts, seize(400));
    assert_eq!(got.expires_at, exp);

    let mut later = env.clone();
    later.block.time = later.block.time.plus_seconds(9_000);
    let got = position(&deps, &later).directed_sale_offer.unwrap();
    assert_eq!(got.expires_at, exp);

    set_offer(
        &mut deps,
        &env,
        BORROWER,
        BTreeMap::new(),
        Timestamp::from_nanos(0),
    )
    .unwrap();
    assert!(position(&deps, &env).directed_sale_offer.is_none());
}

#[test]
fn f1_healthy_exact_fill_clears_offer() {
    let (mut deps, env) = setup_healthy_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(455), future(&env)).unwrap();
    let res = liquidate(&mut deps, &env, OWNER, 450, seize(455)).expect("directed fill");
    assert_eq!(attr(&res, ATTRIBUTE_DIRECTED_SALE), "true");
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
    assert_eq!(
        get_borrower_collateral(deps.as_ref().storage, BORROWER)
            .unwrap()
            .amounts
            .get(COLLATERAL_DENOM)
            .copied(),
        Some(545)
    );
    assert_eq!(
        get_scaled_borrow(deps.as_ref().storage, BORROWER).unwrap(),
        150
    );
    match &res.messages[0].msg {
        CosmosMsg::Bank(BankMsg::Send { to_address, amount }) => {
            assert_eq!(to_address.as_str(), OWNER);
            assert_eq!(amount, &coins(455, COLLATERAL_DENOM));
        }
        other => panic!("{:?}", other),
    }
}

#[test]
fn f2_unhealthy_exact_fill_succeeds() {
    let (mut deps, env) = setup_unhealthy_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(455), future(&env)).unwrap();
    let res = liquidate(&mut deps, &env, OWNER, 395, seize(455)).expect("unhealthy fill");
    assert_eq!(attr(&res, ATTRIBUTE_DIRECTED_SALE), "true");
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
}

#[test]
fn f3_liquidatable_exact_fill_succeeds() {
    let (mut deps, env) = setup_liquidatable_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(455), future(&env)).unwrap();
    let res = liquidate(&mut deps, &env, OWNER, 374, seize(455)).expect("liquidatable fill");
    assert_eq!(attr(&res, ATTRIBUTE_DIRECTED_SALE), "true");
}

#[test]
fn f4_permissionless_directed_fill_skips_load_bearing_gate() {
    let (mut deps, env) = setup_healthy_borrower();
    set_liquidation_access(&mut deps, &env, LiquidationAccess::Permissionless);
    let mut prices = prices_with_collateral("1.0");
    prices.insert(UNRELIABLE_COLLATERAL.to_string(), price_entry("1.0"));
    set_oracle_prices(&mut deps.querier, prices);
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(
            &Addr::unchecked(BORROWER),
            &[coin(1000, UNRELIABLE_COLLATERAL)],
        ),
        ExecuteMsg::AddCollateral {},
    )
    .unwrap();
    let mut prices = prices_with_collateral("1.0");
    prices.insert(
        UNRELIABLE_COLLATERAL.to_string(),
        oracle_price_expired_for(
            Decimal256::from_str("1.0").unwrap(),
            env.block.time,
            DEFAULT_MAX_LIQUIDATION_STALENESS_SECONDS + 1,
        ),
    );
    set_oracle_prices(&mut deps.querier, prices);
    set_offer(&mut deps, &env, BORROWER, seize(455), future(&env)).unwrap();
    let res = liquidate(&mut deps, &env, OTHER, 450, seize(455)).expect("non-owner directed fill");
    assert_eq!(attr(&res, ATTRIBUTE_DIRECTED_SALE), "true");
    assert_eq!(
        get_borrower_collateral(deps.as_ref().storage, BORROWER)
            .unwrap()
            .amounts
            .get(UNRELIABLE_COLLATERAL)
            .copied(),
        Some(1000),
        "unoffered unpriceable collateral stays"
    );
}

#[test]
fn f5_owner_only_rejects_non_owner() {
    let (mut deps, env) = setup_healthy_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(455), future(&env)).unwrap();
    let err = liquidate(&mut deps, &env, OTHER, 450, seize(455)).unwrap_err();
    assert!(matches!(
        err,
        ContractError::NotAuthorizedError { message } if message == ASSERT_LIQUIDATOR_ERR
    ));
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_some());
}

#[test]
fn f7_bonus_cap_still_rejects_directed_fill() {
    let (mut deps, env) = setup_healthy_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(455), future(&env)).unwrap();
    let err = liquidate(&mut deps, &env, OWNER, 400, seize(455)).unwrap_err();
    illegal_contains(err, "liquidation_bonus_rate");
    assert_eq!(
        get_directed_sale_offer(deps.as_ref().storage, BORROWER)
            .unwrap()
            .unwrap()
            .amounts,
        seize(455)
    );
}

#[test]
fn f8_floor_still_rejects_when_remainder_is_valued() {
    let (mut deps, env) = setup_healthy_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(100), future(&env)).unwrap();
    let err = liquidate(&mut deps, &env, OWNER, 200, seize(100)).unwrap_err();
    illegal_contains(err, "below required 100%");
}

#[test]
fn f9_unpriceable_offered_asset_fails_seize() {
    let (mut deps, env) = setup_healthy_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(455), future(&env)).unwrap();
    set_oracle_prices(&mut deps.querier, prices_with_collateral("0"));
    let err = liquidate(&mut deps, &env, OWNER, 450, seize(455)).unwrap_err();
    illegal_contains(err, "unpriceable");
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_some());
}

#[test]
fn f10_full_repay_leaves_leftover_collateral() {
    let (mut deps, env) = setup_healthy_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(605), future(&env)).unwrap();
    let res = liquidate(&mut deps, &env, OWNER, 600, seize(605)).expect("full repay");
    assert_eq!(attr(&res, ATTRIBUTE_DIRECTED_SALE), "true");
    assert!(res
        .attributes
        .iter()
        .all(|a| a.key != ATTRIBUTE_SWEPT_COLLATERAL_JSON));
    assert_eq!(
        get_scaled_borrow(deps.as_ref().storage, BORROWER).unwrap(),
        0
    );
    assert_eq!(
        get_borrower_collateral(deps.as_ref().storage, BORROWER)
            .unwrap()
            .amounts
            .get(COLLATERAL_DENOM)
            .copied(),
        Some(395)
    );
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
}

#[test]
fn f11_post_health_still_required() {
    let (mut deps, env) = setup_unhealthy_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(50), future(&env)).unwrap();
    let err = liquidate(&mut deps, &env, OWNER, 44, seize(50)).unwrap_err();
    illegal_contains(err, "margin_rate");
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_some());
}

#[test]
fn f11_partial_nibble_on_unhealthy_still_fails_post_health() {
    let (mut deps, env) = setup_unhealthy_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(200), future(&env)).unwrap();
    let err = liquidate(&mut deps, &env, OWNER, 44, seize(50)).unwrap_err();
    illegal_contains(err, "margin_rate");
    assert_eq!(
        get_directed_sale_offer(deps.as_ref().storage, BORROWER)
            .unwrap()
            .unwrap()
            .amounts,
        seize(200)
    );
}

#[test]
fn f12_excess_lending_funds_are_refunded() {
    let (mut deps, env) = setup_healthy_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(605), future(&env)).unwrap();
    let res = liquidate(&mut deps, &env, OWNER, 1000, seize(605)).expect("excess repay");
    assert_eq!(res.messages.len(), 2);
    match &res.messages[1].msg {
        CosmosMsg::Bank(BankMsg::Send { to_address, amount }) => {
            assert_eq!(to_address.as_str(), OWNER);
            assert_eq!(amount, &coins(400, LENDING_DENOM));
        }
        other => panic!("{:?}", other),
    }
}

#[test]
fn f13_partial_seize_on_healthy_book_is_directed() {
    let (mut deps, env) = setup_healthy_borrower();
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(455), exp).unwrap();
    let res = liquidate(&mut deps, &env, OWNER, 99, seize(100)).expect("partial directed");
    assert_eq!(attr(&res, ATTRIBUTE_DIRECTED_SALE), "true");
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    assert_eq!(stored.amounts, seize(355));
    assert_eq!(stored.expires_at, exp);
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        1
    );
}

#[test]
fn f13_partial_then_remainder_clears() {
    let (mut deps, env) = setup_healthy_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(455), future(&env)).unwrap();
    liquidate(&mut deps, &env, OWNER, 99, seize(100)).expect("first partial");
    let res = liquidate(&mut deps, &env, OWNER, 349, seize(355)).expect("remainder");
    assert_eq!(attr(&res, ATTRIBUTE_DIRECTED_SALE), "true");
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        1
    );
}

#[test]
fn f13_multi_asset_subset_keeps_other_denom() {
    let (mut deps, env) = setup_healthy_borrower();
    let mut prices = prices_with_collateral("1.0");
    prices.insert(UNRELIABLE_COLLATERAL.to_string(), price_entry("1.0"));
    set_oracle_prices(&mut deps.querier, prices);
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(
            &Addr::unchecked(BORROWER),
            &[coin(100, UNRELIABLE_COLLATERAL)],
        ),
        ExecuteMsg::AddCollateral {},
    )
    .unwrap();
    let exp = future(&env);
    let mut offer = seize(100);
    offer.insert(UNRELIABLE_COLLATERAL.to_string(), Uint128::new(50));
    set_offer(&mut deps, &env, BORROWER, offer, exp).unwrap();
    let res = liquidate(&mut deps, &env, OWNER, 99, seize(100)).expect("btc subset");
    assert_eq!(attr(&res, ATTRIBUTE_DIRECTED_SALE), "true");
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.amounts.get(UNRELIABLE_COLLATERAL).copied(),
        Some(Uint128::new(50))
    );
    assert!(!stored.amounts.contains_key(COLLATERAL_DENOM));
    assert_eq!(stored.expires_at, exp);
}

#[test]
fn f14_bad_debt_sweeps_unoffered_remainder_and_permissionless_still_needs_owner() {
    let (mut deps, env) = setup_healthy_borrower();
    let mut prices = prices_with_collateral("1.0");
    prices.insert(UNRELIABLE_COLLATERAL.to_string(), price_entry("1.0"));
    set_oracle_prices(&mut deps.querier, prices);
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(
            &Addr::unchecked(BORROWER),
            &[coin(100, UNRELIABLE_COLLATERAL)],
        ),
        ExecuteMsg::AddCollateral {},
    )
    .unwrap();
    set_offer(&mut deps, &env, BORROWER, seize(1000), future(&env)).unwrap();
    let mut prices = prices_with_collateral("0.0005");
    prices.insert(
        UNRELIABLE_COLLATERAL.to_string(),
        oracle_price_expired_for(
            Decimal256::from_str("1.0").unwrap(),
            env.block.time,
            DEFAULT_MAX_LIQUIDATION_STALENESS_SECONDS + 1,
        ),
    );
    set_oracle_prices(&mut deps.querier, prices);

    set_liquidation_access(&mut deps, &env, LiquidationAccess::Permissionless);
    let err = liquidate(&mut deps, &env, OTHER, 1, seize(1000)).unwrap_err();
    assert!(
        matches!(
            &err,
            ContractError::NotAuthorizedError { message } if message == ASSERT_OWNER_UNPRICEABLE_ERR
        ),
        "{:?}",
        err
    );
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_some());

    let res = liquidate(&mut deps, &env, OWNER, 1, seize(1000)).expect("owner write-off fill");
    assert_eq!(attr(&res, ATTRIBUTE_DIRECTED_SALE), "true");
    let swept = attr(&res, ATTRIBUTE_SWEPT_COLLATERAL_JSON);
    assert!(swept.contains(UNRELIABLE_COLLATERAL), "{}", swept);
    assert!(get_borrower_collateral(deps.as_ref().storage, BORROWER)
        .unwrap()
        .amounts
        .is_empty());
    assert_eq!(
        get_scaled_borrow(deps.as_ref().storage, BORROWER).unwrap(),
        0
    );
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
}

#[test]
fn f15_empty_seize_is_not_a_directed_fill() {
    let (mut deps, env) = setup_healthy_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(455), future(&env)).unwrap();
    let err = liquidate(&mut deps, &env, OWNER, 450, BTreeMap::new()).unwrap_err();
    illegal_contains(err, "not liquidatable");
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_some());
}

#[test]
fn c1_classic_liquidate_emits_directed_sale_false() {
    let (mut deps, env) = setup_liquidatable_borrower();
    let res = liquidate(&mut deps, &env, OWNER, 374, seize(455)).unwrap();
    assert_eq!(attr(&res, ATTRIBUTE_DIRECTED_SALE), "false");
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
}

#[test]
fn c3_non_exact_seize_on_liquidatable_book_subtracts_seized_from_offer() {
    let (mut deps, env) = setup_liquidatable_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(100), future(&env)).unwrap();
    let res = liquidate(&mut deps, &env, OWNER, 374, seize(455)).expect("classic");
    assert_eq!(attr(&res, ATTRIBUTE_DIRECTED_SALE), "false");
    // Seize consumed the entire listed amount; sync clears the row.
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
}

#[test]
fn c2_over_seize_on_healthy_book_fails_ltv_gate() {
    let (mut deps, env) = setup_healthy_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(100), future(&env)).unwrap();
    let err = liquidate(&mut deps, &env, OWNER, 450, seize(455)).unwrap_err();
    illegal_contains(err, "not liquidatable");
    assert_eq!(
        get_directed_sale_offer(deps.as_ref().storage, BORROWER)
            .unwrap()
            .unwrap()
            .amounts,
        seize(100)
    );
}

#[test]
fn c2_extra_denom_on_healthy_book_fails_ltv_gate() {
    let (mut deps, env) = setup_healthy_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(455), future(&env)).unwrap();
    let mut extra = seize(100);
    extra.insert(UNRELIABLE_COLLATERAL.to_string(), Uint128::new(1));
    let err = liquidate(&mut deps, &env, OWNER, 99, extra).unwrap_err();
    illegal_contains(err, "not liquidatable");
    assert_eq!(
        get_directed_sale_offer(deps.as_ref().storage, BORROWER)
            .unwrap()
            .unwrap()
            .amounts,
        seize(455)
    );
}

#[test]
fn c3_partial_does_not_block_later_classic_liquidation() {
    let (mut deps, env) = setup_healthy_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(455), future(&env)).unwrap();
    liquidate(&mut deps, &env, OWNER, 99, seize(100)).expect("partial directed");
    assert_eq!(
        get_directed_sale_offer(deps.as_ref().storage, BORROWER)
            .unwrap()
            .unwrap()
            .amounts,
        seize(355)
    );
    set_oracle_prices(&mut deps.querier, prices_with_collateral("0.75"));
    let res = liquidate(&mut deps, &env, OWNER, 340, seize(455)).expect("classic over remaining");
    assert_eq!(attr(&res, ATTRIBUTE_DIRECTED_SALE), "false");
    // Classic seize removed more than the listed 355 units, so the basis is empty and
    // the offer is cleared before collateral is re-read.
    assert_eq!(
        get_reserve_state_v1(deps.as_ref().storage)
            .unwrap()
            .borrow_index,
        Decimal256::one()
    );
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
}

#[test]
fn c4_expired_exact_seize_on_healthy_book_fails() {
    let (mut deps, env) = setup_healthy_borrower();
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(455), exp).unwrap();
    let mut later = env.clone();
    later.block.time = exp;
    let err = execute(
        deps.as_mut(),
        later,
        message_info(&Addr::unchecked(OWNER), &[coin(450, LENDING_DENOM)]),
        ExecuteMsg::Liquidate {
            borrower: BORROWER.to_string(),
            collateral_to_seize: seize(455),
        },
    )
    .unwrap_err();
    illegal_contains(err, "not liquidatable");
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_some());
}

#[test]
fn c5_expired_offer_does_not_block_classic_liquidation() {
    let (mut deps, env) = setup_liquidatable_borrower();
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(455), exp).unwrap();
    let mut later = env.clone();
    later.block.time = exp.plus_seconds(1);
    let res = execute(
        deps.as_mut(),
        later,
        message_info(&Addr::unchecked(OWNER), &[coin(374, LENDING_DENOM)]),
        ExecuteMsg::Liquidate {
            borrower: BORROWER.to_string(),
            collateral_to_seize: seize(455),
        },
    )
    .unwrap();
    assert_eq!(attr(&res, ATTRIBUTE_DIRECTED_SALE), "false");
    // The listing expired at `exp`, so the liquidation deletes it instead of rescaling
    // it. The repay still applies: 3601 seconds of accrual put the index just above 1,
    // so a 374 repay removes 373 scaled units and leaves 227.
    assert_eq!(
        get_scaled_borrow(deps.as_ref().storage, BORROWER).unwrap(),
        227
    );
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
}

#[test]
fn c6_permissionless_classic_load_bearing_still_requires_owner() {
    let (mut deps, env) = setup_liquidatable_borrower();
    set_liquidation_access(&mut deps, &env, LiquidationAccess::Permissionless);
    let mut prices = prices_with_collateral("0.83");
    prices.insert(UNRELIABLE_COLLATERAL.to_string(), price_entry("1.0"));
    set_oracle_prices(&mut deps.querier, prices);
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(
            &Addr::unchecked(BORROWER),
            &[coin(1000, UNRELIABLE_COLLATERAL)],
        ),
        ExecuteMsg::AddCollateral {},
    )
    .unwrap();
    let mut prices = prices_with_collateral("0.83");
    prices.insert(
        UNRELIABLE_COLLATERAL.to_string(),
        oracle_price_expired_for(
            Decimal256::from_str("1.0").unwrap(),
            env.block.time,
            DEFAULT_MAX_LIQUIDATION_STALENESS_SECONDS + 1,
        ),
    );
    set_oracle_prices(&mut deps.querier, prices);
    let err = liquidate(&mut deps, &env, OTHER, 374, seize(455)).unwrap_err();
    assert!(matches!(
        err,
        ContractError::NotAuthorizedError { message } if message == ASSERT_OWNER_UNPRICEABLE_ERR
    ));
}

#[test]
fn i1_remove_can_leave_offer_larger_than_balance() {
    let (mut deps, env) = setup_borrower(100, "1.0");
    set_offer(&mut deps, &env, BORROWER, seize(800), future(&env)).unwrap();
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(BORROWER), &[]),
        ExecuteMsg::RemoveCollateral {
            to_remove: seize(300),
        },
    )
    .expect("remove stays healthy");
    assert_eq!(
        get_directed_sale_offer(deps.as_ref().storage, BORROWER)
            .unwrap()
            .unwrap()
            .amounts,
        seize(800)
    );
    let err = liquidate(&mut deps, &env, OWNER, 100, seize(800)).unwrap_err();
    illegal_contains(err, "insufficient collateral");
}

#[test]
fn full_repay_clears_the_offer_and_leaves_the_version() {
    let (mut deps, env) = setup_healthy_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(100), future(&env)).unwrap();
    let version = get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap();
    repay(&mut deps, &env, 600).unwrap();
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        version
    );
    assert!(position(&deps, &env).directed_sale_offer.is_none());
    let err = liquidate(&mut deps, &env, OWNER, 1, seize(100)).unwrap_err();
    illegal_contains(err, "no debt");
}

#[test]
fn i3_add_collateral_leaves_the_offer() {
    let (mut deps, env) = setup_healthy_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(400), future(&env)).unwrap();
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(BORROWER), &[coin(50, COLLATERAL_DENOM)]),
        ExecuteMsg::AddCollateral {},
    )
    .unwrap();
    assert_eq!(
        get_directed_sale_offer(deps.as_ref().storage, BORROWER)
            .unwrap()
            .unwrap()
            .amounts,
        seize(400)
    );
}

#[test]
fn version_must_be_stored_plus_one() {
    let (mut deps, env) = setup_healthy_borrower();
    let err = execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(BORROWER), &[]),
        ExecuteMsg::AdjustDirectedCollateralSale {
            adjustments: delta(100),
            expires_at: future(&env),
            version: 2,
        },
    )
    .unwrap_err();
    illegal_contains(err, "version must be 1");

    set_offer(&mut deps, &env, BORROWER, seize(100), future(&env)).unwrap();
    let err = execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(BORROWER), &[]),
        ExecuteMsg::AdjustDirectedCollateralSale {
            adjustments: delta(10),
            expires_at: future(&env),
            version: 1,
        },
    )
    .unwrap_err();
    illegal_contains(err, "version must be 2");
}

#[test]
fn fill_does_not_reset_version_and_increase_after_fill_is_residual() {
    let (mut deps, env) = setup_healthy_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(455), future(&env)).unwrap();
    liquidate(&mut deps, &env, OWNER, 450, seize(455)).expect("fill 455");
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        1
    );

    let res = adjust(&mut deps, &env, BORROWER, delta(10), future(&env)).expect("+10 after fill");
    assert_eq!(attr(&res, ATTRIBUTE_VERSION), "2");
    assert_eq!(
        get_directed_sale_offer(deps.as_ref().storage, BORROWER)
            .unwrap()
            .unwrap()
            .amounts,
        seize(10)
    );
    liquidate(&mut deps, &env, OWNER, 10, seize(10)).expect("fill residual 10");
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
    assert_eq!(
        get_borrower_collateral(deps.as_ref().storage, BORROWER)
            .unwrap()
            .amounts
            .get(COLLATERAL_DENOM)
            .copied(),
        Some(535)
    );
}

#[test]
fn decrease_after_full_fill_errors_without_bumping_version() {
    let (mut deps, env) = setup_healthy_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(455), future(&env)).unwrap();
    liquidate(&mut deps, &env, OWNER, 450, seize(455)).unwrap();
    let version = get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap();
    let err = adjust(&mut deps, &env, BORROWER, delta(-50), future(&env)).unwrap_err();
    not_found_contains(err, "directed sale offer");
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        version
    );
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
}

#[test]
fn cancel_when_no_offer_errors_without_bumping_version() {
    let (mut deps, env) = setup_healthy_borrower();
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        0
    );
    let err = set_offer(
        &mut deps,
        &env,
        BORROWER,
        BTreeMap::new(),
        Timestamp::from_nanos(0),
    )
    .unwrap_err();
    not_found_contains(err, "directed sale offer");
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        0
    );
}

#[test]
fn cancel_after_full_fill_errors_without_bumping_version() {
    let (mut deps, env) = setup_healthy_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(455), future(&env)).unwrap();
    liquidate(&mut deps, &env, OWNER, 450, seize(455)).unwrap();
    let version = get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap();
    let err = set_offer(
        &mut deps,
        &env,
        BORROWER,
        BTreeMap::new(),
        Timestamp::from_nanos(0),
    )
    .unwrap_err();
    not_found_contains(err, "directed sale offer");
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        version
    );
}

#[test]
fn cancel_on_expired_stored_offer_errors_without_bumping_version() {
    let (mut deps, env) = setup_healthy_borrower();
    store_expired_offer(&mut deps, &env, seize(100));
    set_directed_sale_version(deps.as_mut().storage, BORROWER, 0).unwrap();
    let err = set_offer(
        &mut deps,
        &env,
        BORROWER,
        BTreeMap::new(),
        Timestamp::from_nanos(0),
    )
    .unwrap_err();
    not_found_contains(err, "directed sale offer");
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        0
    );
    assert_eq!(
        get_directed_sale_offer(deps.as_ref().storage, BORROWER)
            .unwrap()
            .unwrap()
            .amounts,
        seize(100)
    );
}

#[test]
fn reduce_when_no_offer_errors_without_bumping_version() {
    let (mut deps, env) = setup_healthy_borrower();
    let err = adjust(&mut deps, &env, BORROWER, delta(-10), future(&env)).unwrap_err();
    not_found_contains(err, "directed sale offer");
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        0
    );
}

#[test]
fn reduce_on_expired_stored_offer_errors_without_bumping_version() {
    let (mut deps, env) = setup_healthy_borrower();
    store_expired_offer_past(&mut deps, &env, seize(400));
    set_directed_sale_version(deps.as_mut().storage, BORROWER, 2).unwrap();
    let err = adjust(&mut deps, &env, BORROWER, delta(-100), future(&env)).unwrap_err();
    not_found_contains(err, "directed sale offer");
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        2
    );
}

#[test]
fn all_zero_cancel_fails_when_no_offer_or_expired_offer() {
    let (mut deps, env) = setup_healthy_borrower();
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        0
    );
    let err = cancel_single_zero(&mut deps, &env, BORROWER, COLLATERAL_DENOM).unwrap_err();
    not_found_contains(err, "directed sale offer");
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        0
    );

    store_expired_offer_past(&mut deps, &env, seize(50));
    set_directed_sale_version(deps.as_mut().storage, BORROWER, 0).unwrap();
    let err = cancel_single_zero(&mut deps, &env, BORROWER, COLLATERAL_DENOM).unwrap_err();
    not_found_contains(err, "directed sale offer");
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        0
    );
}

#[test]
fn wrong_version_without_live_offer_fails_illegal_argument_not_not_found() {
    let (mut deps, env) = setup_healthy_borrower();
    for adjustments in [BTreeMap::new(), {
        let mut m = BTreeMap::new();
        m.insert(COLLATERAL_DENOM.to_string(), Int128::from(-10i128));
        m
    }] {
        let err = adjust_with_version(&mut deps, &env, BORROWER, adjustments, future(&env), 99)
            .unwrap_err();
        illegal_contains(err, "version must be");
        assert_eq!(
            get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
            0
        );
    }
}

#[test]
fn negative_only_on_absent_asset_leaves_live_offer_and_emits_empty_applied() {
    let (mut deps, env) = setup_healthy_borrower();
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(100), exp).unwrap();
    let mut absent = BTreeMap::new();
    absent.insert(UNRELIABLE_COLLATERAL.to_string(), Int128::from(-50i128));
    let res = adjust(&mut deps, &env, BORROWER, absent, future(&env)).expect("noop reduce");
    assert_eq!(attr(&res, ATTRIBUTE_APPLIED_JSON), "{}");
    assert_eq!(attr(&res, ATTRIBUTE_VERSION), "2");
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    assert_eq!(stored.amounts, seize(100));
    assert_eq!(stored.expires_at, exp);
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        2
    );
}

#[test]
fn increase_after_expired_offer_with_other_asset_drops_stale_denom() {
    let (mut deps, env) = setup_healthy_borrower();
    let mut stale_b = BTreeMap::new();
    stale_b.insert(UNRELIABLE_COLLATERAL.to_string(), Uint128::new(400));
    store_expired_offer(&mut deps, &env, stale_b);
    set_directed_sale_version(deps.as_mut().storage, BORROWER, 0).unwrap();

    let exp = future(&env);
    let mut mixed = BTreeMap::new();
    mixed.insert(COLLATERAL_DENOM.to_string(), Int128::from(50i128));
    mixed.insert(UNRELIABLE_COLLATERAL.to_string(), Int128::from(-20i128));
    let res = adjust(&mut deps, &env, BORROWER, mixed, exp).expect("mixed increase");
    assert_eq!(
        attr(&res, ATTRIBUTE_APPLIED_JSON),
        format!(r#"{{"{}":"50"}}"#, COLLATERAL_DENOM)
    );
    assert_eq!(attr(&res, ATTRIBUTE_VERSION), "1");
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    assert_eq!(stored.amounts, seize(50));
    assert_eq!(stored.expires_at, exp);
    assert!(!stored.amounts.contains_key(UNRELIABLE_COLLATERAL));
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        1
    );
}

#[test]
fn partial_fill_then_over_reduce_clamps_clears_and_bumps_version() {
    let (mut deps, env) = setup_healthy_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(200), future(&env)).unwrap();
    liquidate(&mut deps, &env, OWNER, 99, seize(100)).expect("partial fill");
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    assert_eq!(stored.amounts, seize(100));

    let res = adjust(&mut deps, &env, BORROWER, delta(-200), future(&env)).expect("over-reduce");
    assert_eq!(
        attr(&res, ATTRIBUTE_APPLIED_JSON),
        format!(r#"{{"{}":"-100"}}"#, COLLATERAL_DENOM)
    );
    assert_eq!(attr(&res, ATTRIBUTE_EXPIRES_AT), "0");
    assert_eq!(attr(&res, ATTRIBUTE_VERSION), "2");
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        2
    );
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
}

#[test]
fn increase_with_expired_stored_offer_ignores_stale_amounts() {
    let (mut deps, env) = setup_healthy_borrower();
    store_expired_offer(&mut deps, &env, seize(400));
    set_directed_sale_version(deps.as_mut().storage, BORROWER, 0).unwrap();
    let exp = future(&env);
    adjust(&mut deps, &env, BORROWER, delta(50), exp).expect("fresh increase");
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    assert_eq!(stored.amounts, seize(50));
    assert_eq!(stored.expires_at, exp);
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        1
    );
}

#[test]
fn multi_asset_decrease_still_applies_when_one_asset_already_zero() {
    let (mut deps, env) = setup_healthy_borrower();
    set_oracle_prices(&mut deps.querier, {
        let mut p = prices_with_collateral("1.0");
        p.insert(UNRELIABLE_COLLATERAL.to_string(), price_entry("1.0"));
        p
    });
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(
            &Addr::unchecked(BORROWER),
            &[coin(1000, UNRELIABLE_COLLATERAL)],
        ),
        ExecuteMsg::AddCollateral {},
    )
    .unwrap();

    let mut open = BTreeMap::new();
    open.insert(COLLATERAL_DENOM.to_string(), Int128::from(50i128));
    open.insert(UNRELIABLE_COLLATERAL.to_string(), Int128::from(20i128));
    adjust(&mut deps, &env, BORROWER, open, future(&env)).unwrap();

    adjust(&mut deps, &env, BORROWER, delta(-50), future(&env)).unwrap();
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.amounts.get(UNRELIABLE_COLLATERAL).copied(),
        Some(Uint128::new(20))
    );
    assert!(!stored.amounts.contains_key(COLLATERAL_DENOM));

    let mut close = BTreeMap::new();
    close.insert(COLLATERAL_DENOM.to_string(), Int128::from(-50i128));
    close.insert(UNRELIABLE_COLLATERAL.to_string(), Int128::from(-20i128));
    let res = adjust(&mut deps, &env, BORROWER, close, future(&env)).expect("clamp A, clear B");
    assert!(attr(&res, ATTRIBUTE_APPLIED_JSON).contains(UNRELIABLE_COLLATERAL));
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
}

#[test]
fn decrease_after_full_repay_does_not_require_debt() {
    let (mut deps, env) = setup_healthy_borrower();
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(100), exp).unwrap();
    repay(&mut deps, &env, 600).unwrap();
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
    // The repay deleted the row. Put a listing back so a decrease can still run
    // when scaled debt is already zero.
    set_directed_sale_offer(
        deps.as_mut().storage,
        BORROWER,
        &DirectedSaleOfferV1 {
            amounts: seize(100),
            expires_at: exp,
        },
    )
    .unwrap();
    adjust(&mut deps, &env, BORROWER, delta(-40), future(&env)).expect("decrease with no debt");
    assert_eq!(
        get_directed_sale_offer(deps.as_ref().storage, BORROWER)
            .unwrap()
            .unwrap()
            .amounts,
        seize(60)
    );
    let err = adjust(&mut deps, &env, BORROWER, delta(10), future(&env)).unwrap_err();
    illegal_contains(err, "no debt");
}

#[test]
fn partial_repay_below_the_cap_keeps_the_offer() {
    let (mut deps, env) = setup_healthy_borrower();
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(100), exp).unwrap();
    let version = get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap();
    repay(&mut deps, &env, 1).unwrap();
    assert_eq!(
        get_reserve_state_v1(deps.as_ref().storage)
            .unwrap()
            .borrow_index,
        Decimal256::one()
    );
    assert_eq!(
        get_scaled_borrow(deps.as_ref().storage, BORROWER).unwrap(),
        599
    );
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    assert_eq!(stored.amounts, seize(100));
    assert_eq!(stored.expires_at, exp);
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        version
    );
}

#[test]
fn partial_repay_above_the_cap_floors_the_offer() {
    let (mut deps, env) = setup_healthy_borrower();
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(1000), exp).unwrap();
    repay(&mut deps, &env, 1).unwrap();
    assert_eq!(
        get_reserve_state_v1(deps.as_ref().storage)
            .unwrap()
            .borrow_index,
        Decimal256::one()
    );
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    // floor(1000 * (599 * 1.02) / 1000) = 610. Collateral balance is 1000, so the clamp is a no-op.
    assert_eq!(stored.amounts, seize(610));
    assert_eq!(stored.expires_at, exp);
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        1
    );
}

#[test]
fn partial_repay_deletes_an_expired_offer() {
    let (mut deps, env) = setup_healthy_borrower();
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(100), exp).unwrap();
    let version = get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap();
    // At `exp` the listing is expired: `now == expires_at` is the boundary `is_live`
    // treats as dead. Drop every oracle price — the sync must delete the expired row
    // before it reads balances or queries prices.
    set_oracle_prices(&mut deps.querier, HashMap::new());
    let mut later = env.clone();
    later.block.time = exp;
    // 3600 seconds of accrual put the index just above 1, so a 100 repay removes 99
    // scaled units (floor(100 / borrow_index)) and leaves 501.
    repay(&mut deps, &later, 100).unwrap();
    assert_eq!(
        get_scaled_borrow(deps.as_ref().storage, BORROWER).unwrap(),
        501
    );
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        version
    );
}

#[test]
fn repay_with_a_stale_collateral_price_keeps_the_clamped_offer() {
    let (mut deps, env) = setup_borrower(100, "1.0");
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(800), exp).unwrap();
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(BORROWER), &[]),
        ExecuteMsg::RemoveCollateral {
            to_remove: seize(300),
        },
    )
    .expect("remove stays healthy");
    let mut prices = HashMap::new();
    prices.insert(LENDING_DENOM.to_string(), price_entry("1.0"));
    prices.insert(
        COLLATERAL_DENOM.to_string(),
        stale_oracle_price(Decimal256::one(), env.block.time),
    );
    set_oracle_prices(&mut deps.querier, prices);
    repay(&mut deps, &env, 1).unwrap();
    assert_eq!(
        get_scaled_borrow(deps.as_ref().storage, BORROWER).unwrap(),
        99
    );
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    // Balance is 700. The stale collateral price skips the dollar cap, which would
    // otherwise floor 700 down to the ~101 payoff cap.
    assert_eq!(stored.amounts, seize(700));
    assert_eq!(stored.expires_at, exp);
}

#[test]
fn borrow_after_full_repay_leaves_no_offer() {
    let (mut deps, env) = setup_healthy_borrower();
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(100), exp).unwrap();
    repay(&mut deps, &env, 600).unwrap();
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
    set_directed_sale_offer(
        deps.as_mut().storage,
        BORROWER,
        &DirectedSaleOfferV1 {
            amounts: seize(100),
            expires_at: exp,
        },
    )
    .unwrap();
    borrow_more(&mut deps, &env, 20).unwrap();
    assert_eq!(
        get_scaled_borrow(deps.as_ref().storage, BORROWER).unwrap(),
        20
    );
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
    let err = liquidate(&mut deps, &env, OWNER, 20, seize(100)).unwrap_err();
    illegal_contains(err, "not liquidatable");
    assert_eq!(
        get_borrower_collateral(deps.as_ref().storage, BORROWER)
            .unwrap()
            .amounts
            .get(COLLATERAL_DENOM)
            .copied(),
        Some(1000)
    );
}

#[test]
fn borrow_fits_oversized_live_offer_against_current_scaled() {
    let (mut deps, env) = setup_healthy_borrower();
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(1000), exp).unwrap();
    let version = get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap();
    borrow_more(&mut deps, &env, 20).unwrap();
    assert_eq!(
        get_scaled_borrow(deps.as_ref().storage, BORROWER).unwrap(),
        620
    );
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    // Cap for scaled 600 before the borrow uses ceil(underlying payoff) × bonus:
    // floor(1000 * (600 * 1.02) / 1000) = 612.
    assert_eq!(stored.amounts, seize(612));
    assert_eq!(stored.expires_at, exp);
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        version
    );
}

#[test]
fn borrow_keeps_a_live_offer_already_within_the_cap() {
    let (mut deps, env) = setup_healthy_borrower();
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(100), exp).unwrap();
    let version = get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap();
    borrow_more(&mut deps, &env, 20).unwrap();
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    assert_eq!(stored.amounts, seize(100));
    assert_eq!(stored.expires_at, exp);
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        version
    );
}

#[test]
fn borrow_clamps_a_live_offer_to_the_listed_collateral_balance() {
    let (mut deps, env) = setup_healthy_borrower();
    let mut prices = prices_with_collateral("1.0");
    prices.insert(UNRELIABLE_COLLATERAL.to_string(), price_entry("1.0"));
    set_oracle_prices(&mut deps.querier, prices);
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(
            &Addr::unchecked(BORROWER),
            &[coin(200, UNRELIABLE_COLLATERAL)],
        ),
        ExecuteMsg::AddCollateral {},
    )
    .unwrap();
    let exp = future(&env);
    let mut offer = BTreeMap::new();
    offer.insert(UNRELIABLE_COLLATERAL.to_string(), Uint128::new(200));
    set_offer(&mut deps, &env, BORROWER, offer, exp).unwrap();
    let mut to_remove = BTreeMap::new();
    to_remove.insert(UNRELIABLE_COLLATERAL.to_string(), Uint128::new(150));
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(BORROWER), &[]),
        ExecuteMsg::RemoveCollateral { to_remove },
    )
    .expect("remove stays healthy");
    borrow_more(&mut deps, &env, 20).unwrap();
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    // The listed 200 is worth less than the 612 cap, so only the clamp to the 50 still held
    // applies.
    let mut expected = BTreeMap::new();
    expected.insert(UNRELIABLE_COLLATERAL.to_string(), Uint128::new(50));
    assert_eq!(stored.amounts, expected);
    assert_eq!(stored.expires_at, exp);
}

#[test]
fn borrow_deletes_an_expired_offer() {
    let (mut deps, env) = setup_healthy_borrower();
    set_directed_sale_offer(
        deps.as_mut().storage,
        BORROWER,
        &DirectedSaleOfferV1 {
            amounts: seize(100),
            expires_at: env.block.time,
        },
    )
    .unwrap();
    borrow_more(&mut deps, &env, 20).unwrap();
    assert_eq!(
        get_scaled_borrow(deps.as_ref().storage, BORROWER).unwrap(),
        620
    );
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
}

#[test]
fn rejected_borrow_keeps_an_expired_offer() {
    let (mut deps, env) = setup_healthy_borrower();
    let exp = env.block.time;
    set_directed_sale_offer(
        deps.as_mut().storage,
        BORROWER,
        &DirectedSaleOfferV1 {
            amounts: seize(100),
            expires_at: exp,
        },
    )
    .unwrap();
    let err = borrow_more(&mut deps, &env, 500).unwrap_err();
    illegal_contains(err, "Loan-to-value");
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    assert_eq!(stored.amounts, seize(100));
    assert_eq!(stored.expires_at, exp);
}

#[test]
fn directed_fill_of_a_subset_applies_the_cap_to_what_remains() {
    let (mut deps, env) = setup_healthy_borrower();
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(1000), exp).unwrap();
    let res = liquidate(&mut deps, &env, OWNER, 99, seize(100)).expect("subset");
    assert_eq!(attr(&res, ATTRIBUTE_DIRECTED_SALE), "true");
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    // Seize 100 leaves 900. Debt payoff is 501. floor(900 * (501 * 1.02) / 900) = 511.
    assert_eq!(stored.amounts, seize(511));
    assert_eq!(stored.expires_at, exp);
    assert_eq!(
        get_directed_sale_version(deps.as_ref().storage, BORROWER).unwrap(),
        1
    );
}

#[test]
fn full_repay_directed_subset_seize_clears_offer_when_basis_remains() {
    let (mut deps, env) = setup_healthy_borrower();
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(1000), exp).unwrap();
    let res = liquidate(&mut deps, &env, OWNER, 600, seize(600)).expect("full repay subset");
    assert_eq!(attr(&res, ATTRIBUTE_DIRECTED_SALE), "true");
    assert_eq!(
        get_scaled_borrow(deps.as_ref().storage, BORROWER).unwrap(),
        0
    );
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
}

#[test]
fn classic_write_off_with_live_offer_clears_directed_sale() {
    let (mut deps, env) = setup_liquidatable_borrower();
    set_offer(&mut deps, &env, BORROWER, seize(100), future(&env)).unwrap();
    set_oracle_prices(&mut deps.querier, prices_with_collateral("0.0005"));
    let res = liquidate(&mut deps, &env, OWNER, 1, seize(1000)).expect("classic write-off");
    assert_eq!(attr(&res, ATTRIBUTE_DIRECTED_SALE), "false");
    assert_eq!(
        get_scaled_borrow(deps.as_ref().storage, BORROWER).unwrap(),
        0
    );
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
}

#[test]
fn repay_cap_uses_ceil_when_borrow_index_above_one() {
    let (mut deps, env) = setup_healthy_borrower();
    let mut later = env.clone();
    later.block.time = later.block.time.plus_seconds(3601);
    let exp = later.block.time.plus_seconds(3_600);
    set_offer(&mut deps, &later, BORROWER, seize(1000), exp).unwrap();
    repay(&mut deps, &later, 100).unwrap();
    let reserve = get_reserve_state_v1(deps.as_ref().storage).unwrap();
    let scaled = get_scaled_borrow(deps.as_ref().storage, BORROWER).unwrap();
    assert!(reserve.borrow_index > Decimal256::one());
    let payoff_floor = scaled_to_underlying_borrow(scaled, reserve.borrow_index).unwrap();
    let payoff_ceil = scaled_to_underlying_borrow_ceil(scaled, reserve.borrow_index).unwrap();
    assert!(payoff_ceil > payoff_floor);
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    let lending_usd = Decimal256::one();
    let cap_ceil = lending_usd
        .checked_mul(Decimal256::from_ratio(
            Uint128::from(payoff_ceil),
            Uint128::from(1u128),
        ))
        .unwrap()
        .checked_mul(Decimal256::from_ratio(102u128, 100u128))
        .unwrap();
    let offer_usd = lending_usd
        .checked_mul(Decimal256::from_ratio(
            Uint128::from(1000u128),
            Uint128::from(1u128),
        ))
        .unwrap();
    let quotient = Uint256::from(1000u128).full_mul(cap_ceil.atomics())
        / cosmwasm_std::Uint512::from(offer_usd.atomics());
    let expected = Uint128::try_from(quotient).unwrap().u128();
    assert_eq!(stored.amounts, seize(expected));
}

#[test]
fn repay_with_stale_lending_price_keeps_clamped_offer() {
    let (mut deps, env) = setup_borrower(100, "1.0");
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(800), exp).unwrap();
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(BORROWER), &[]),
        ExecuteMsg::RemoveCollateral {
            to_remove: seize(300),
        },
    )
    .expect("remove stays healthy");
    let mut prices = HashMap::new();
    prices.insert(
        LENDING_DENOM.to_string(),
        stale_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(COLLATERAL_DENOM.to_string(), price_entry("1.0"));
    set_oracle_prices(&mut deps.querier, prices);
    repay(&mut deps, &env, 1).unwrap();
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    assert_eq!(stored.amounts, seize(700));
}

#[test]
fn liquidate_under_stale_collateral_price_keeps_clamped_listing() {
    let (mut deps, env) = setup_liquidatable_borrower();
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(1000), exp).unwrap();
    let mut prices = prices_with_collateral("0.83");
    prices.insert(
        COLLATERAL_DENOM.to_string(),
        stale_oracle_price(Decimal256::from_str("0.83").unwrap(), env.block.time),
    );
    set_oracle_prices(&mut deps.querier, prices);
    let res =
        liquidate(&mut deps, &env, OWNER, 374, seize(455)).expect("directed stale shrink skipped");
    assert_eq!(attr(&res, ATTRIBUTE_DIRECTED_SALE), "true");
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    // Listed 1000 minus the directed seize of 455 leaves 545, equal to the post-seizure balance.
    // The stale collateral price skips the dollar cap.
    assert_eq!(stored.amounts, seize(545));
    assert_eq!(stored.expires_at, exp);
}

#[test]
fn liquidate_under_stale_collateral_price_clamps_listing_to_balance() {
    let (mut deps, env) = setup_healthy_borrower();
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(1000), exp).unwrap();
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(BORROWER), &[]),
        ExecuteMsg::RemoveCollateral {
            to_remove: seize(50),
        },
    )
    .expect("remove stays healthy");
    let mut prices = prices_with_collateral("0.83");
    prices.insert(
        COLLATERAL_DENOM.to_string(),
        stale_oracle_price(Decimal256::from_str("0.83").unwrap(), env.block.time),
    );
    set_oracle_prices(&mut deps.querier, prices);
    let res = liquidate(&mut deps, &env, OWNER, 374, seize(455)).expect("directed fill");
    assert_eq!(attr(&res, ATTRIBUTE_DIRECTED_SALE), "true");
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    // Listed 1000 minus the seize of 455 leaves 545, above the 495 still held (950 - 455).
    // The stale collateral price skips the dollar cap, so only the clamp applies.
    assert_eq!(stored.amounts, seize(495));
    assert_eq!(stored.expires_at, exp);
}

#[test]
fn liquidate_with_stale_lending_price_skips_the_dollar_cap() {
    let (mut deps, env) = setup_healthy_borrower();
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(1000), exp).unwrap();
    let mut prices = prices_with_collateral("1.0");
    prices.insert(
        LENDING_DENOM.to_string(),
        stale_oracle_price(Decimal256::one(), env.block.time),
    );
    set_oracle_prices(&mut deps.querier, prices);
    let res = liquidate(&mut deps, &env, OWNER, 99, seize(100)).expect("directed fill");
    assert_eq!(attr(&res, ATTRIBUTE_DIRECTED_SALE), "true");
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    // With fresh prices this would cap to 511. A stale lending price leaves 1000 - 100 = 900.
    assert_eq!(stored.amounts, seize(900));
    assert_eq!(stored.expires_at, exp);
}

#[test]
fn liquidate_clamps_listing_to_post_seizure_collateral_balance() {
    let (mut deps, env) = setup_borrower(400, "1.0");
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(1000), exp).unwrap();
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(BORROWER), &[]),
        ExecuteMsg::RemoveCollateral {
            to_remove: seize(300),
        },
    )
    .expect("remove stays healthy");
    let res = liquidate(&mut deps, &env, OWNER, 99, seize(100)).expect("subset");
    assert_eq!(attr(&res, ATTRIBUTE_DIRECTED_SALE), "true");
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    // Offer basis 900 exceeds the 600 balance left after the seize; sync clamps to 600, then
    // caps to floor(600 * (301 * 1.02) / 600) = 307.
    assert_eq!(stored.amounts, seize(307));
}

#[test]
fn multi_asset_precision_shrink_and_clamp_to_empty() {
    let (mut deps, env) = setup_healthy_borrower();
    let mut prices = prices_with_collateral("1.0");
    prices.insert(
        COLLATERAL_DENOM.to_string(),
        collateral_price_entry("1000000", 6),
    );
    set_oracle_prices(&mut deps.querier, prices.clone());
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(1000), exp).unwrap();
    liquidate(&mut deps, &env, OWNER, 99, seize(100)).expect("precision-6 shrink");
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    assert_eq!(stored.amounts, seize(511));

    let (mut deps, env) = setup_healthy_borrower();
    let mut prices = prices_with_collateral("1.0");
    prices.insert(
        UNRELIABLE_COLLATERAL.to_string(),
        collateral_price_entry("2000000000", 9),
    );
    set_oracle_prices(&mut deps.querier, prices);
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(
            &Addr::unchecked(BORROWER),
            &[coin(500_000_000, UNRELIABLE_COLLATERAL)],
        ),
        ExecuteMsg::AddCollateral {},
    )
    .unwrap();
    let exp = future(&env);
    let mut offer = seize(100);
    offer.insert(UNRELIABLE_COLLATERAL.to_string(), Uint128::new(100_000_000));
    set_offer(&mut deps, &env, BORROWER, offer, exp).unwrap();
    repay(&mut deps, &env, 50).unwrap();
    let stored = get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .unwrap();
    assert!(stored
        .amounts
        .get(UNRELIABLE_COLLATERAL)
        .is_some_and(|a| !a.is_zero()));

    let (mut deps, env) = setup_borrower(50, "1.0");
    let mut prices = prices_with_collateral("1.0");
    prices.insert(UNRELIABLE_COLLATERAL.to_string(), price_entry("1.0"));
    set_oracle_prices(&mut deps.querier, prices);
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(
            &Addr::unchecked(BORROWER),
            &[coin(200, UNRELIABLE_COLLATERAL)],
        ),
        ExecuteMsg::AddCollateral {},
    )
    .unwrap();
    let exp = future(&env);
    let mut offer = BTreeMap::new();
    offer.insert(UNRELIABLE_COLLATERAL.to_string(), Uint128::new(100));
    set_offer(&mut deps, &env, BORROWER, offer, exp).unwrap();
    let mut to_remove = BTreeMap::new();
    to_remove.insert(UNRELIABLE_COLLATERAL.to_string(), Uint128::new(200));
    execute(
        deps.as_mut(),
        env.clone(),
        message_info(&Addr::unchecked(BORROWER), &[]),
        ExecuteMsg::RemoveCollateral { to_remove },
    )
    .expect("remove listed collateral");
    repay(&mut deps, &env, 1).unwrap();
    assert!(get_directed_sale_offer(deps.as_ref().storage, BORROWER)
        .unwrap()
        .is_none());
}

fn opt_attr<'a>(res: &'a cosmwasm_std::Response, key: &str) -> Option<&'a str> {
    res.attributes
        .iter()
        .find(|a| a.key == key)
        .map(|a| a.value.as_str())
}

#[test]
fn repay_emits_directed_sale_offer_json_only_when_offer_changes() {
    use crate::constants::ATTRIBUTE_DIRECTED_SALE_OFFER_JSON;

    // No offer stored: attribute is omitted on partial and full repay.
    let (mut deps, env) = setup_healthy_borrower();
    let res = repay(&mut deps, &env, 1).unwrap();
    assert_eq!(opt_attr(&res, ATTRIBUTE_DIRECTED_SALE_OFFER_JSON), None);
    let res = repay(&mut deps, &env, 599).unwrap();
    assert_eq!(opt_attr(&res, ATTRIBUTE_DIRECTED_SALE_OFFER_JSON), None);

    // Live offer already within cap: unchanged, so attribute is omitted.
    let (mut deps, env) = setup_healthy_borrower();
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(100), exp).unwrap();
    let res = repay(&mut deps, &env, 1).unwrap();
    assert_eq!(opt_attr(&res, ATTRIBUTE_DIRECTED_SALE_OFFER_JSON), None);

    // Oversized live offer shrunk by repay: emits updated JSON map.
    let (mut deps, env) = setup_healthy_borrower();
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(1000), exp).unwrap();
    let res = repay(&mut deps, &env, 1).unwrap();
    assert_eq!(
        opt_attr(&res, ATTRIBUTE_DIRECTED_SALE_OFFER_JSON),
        Some(format!("{{\"{}\":\"610\"}}", COLLATERAL_DENOM).as_str())
    );

    // Full repay clears the remaining offer: emits "{}".
    let res = repay(&mut deps, &env, 599).unwrap();
    assert_eq!(
        opt_attr(&res, ATTRIBUTE_DIRECTED_SALE_OFFER_JSON),
        Some("{}")
    );
}

#[test]
fn borrow_emits_directed_sale_offer_json_only_when_offer_changes() {
    use crate::constants::ATTRIBUTE_DIRECTED_SALE_OFFER_JSON;

    let borrow_10 = |deps: &mut Deps, env: &Env| {
        execute(
            deps.as_mut(),
            env.clone(),
            message_info(&Addr::unchecked(BORROWER), &[]),
            ExecuteMsg::Borrow {
                amount: Uint128::new(10),
            },
        )
        .unwrap()
    };

    // No offer stored: attribute is omitted.
    let (mut deps, env) = setup_healthy_borrower();
    let res = borrow_10(&mut deps, &env);
    assert_eq!(opt_attr(&res, ATTRIBUTE_DIRECTED_SALE_OFFER_JSON), None);

    // Live offer already within cap: unchanged, so attribute is omitted.
    let (mut deps, env) = setup_healthy_borrower();
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(100), exp).unwrap();
    let res = borrow_10(&mut deps, &env);
    assert_eq!(opt_attr(&res, ATTRIBUTE_DIRECTED_SALE_OFFER_JSON), None);

    // Oversized live offer shrunk against pre-borrow debt: emits updated JSON map.
    let (mut deps, env) = setup_healthy_borrower();
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(1000), exp).unwrap();
    let res = borrow_10(&mut deps, &env);
    assert_eq!(
        opt_attr(&res, ATTRIBUTE_DIRECTED_SALE_OFFER_JSON),
        Some(format!("{{\"{}\":\"612\"}}", COLLATERAL_DENOM).as_str())
    );

    // Expired offer cleared on borrow: emits "{}".
    let (mut deps, env) = setup_healthy_borrower();
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(100), exp).unwrap();
    let mut later = env.clone();
    later.block.time = exp;
    let res = borrow_10(&mut deps, &later);
    assert_eq!(
        opt_attr(&res, ATTRIBUTE_DIRECTED_SALE_OFFER_JSON),
        Some("{}")
    );
}

#[test]
fn liquidate_emits_directed_sale_offer_json_only_when_offer_changes() {
    use crate::constants::ATTRIBUTE_DIRECTED_SALE_OFFER_JSON;

    // Subset directed fill shrinks the remaining offer: emits updated JSON map.
    let (mut deps, env) = setup_healthy_borrower();
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(1000), exp).unwrap();
    let res = liquidate(&mut deps, &env, OWNER, 99, seize(100)).unwrap();
    assert_eq!(
        opt_attr(&res, ATTRIBUTE_DIRECTED_SALE_OFFER_JSON),
        Some(format!("{{\"{}\":\"511\"}}", COLLATERAL_DENOM).as_str())
    );

    // Exact fill clears the offer: emits "{}".
    let (mut deps, env) = setup_healthy_borrower();
    let exp = future(&env);
    set_offer(&mut deps, &env, BORROWER, seize(100), exp).unwrap();
    let res = liquidate(&mut deps, &env, OWNER, 99, seize(100)).unwrap();
    assert_eq!(
        opt_attr(&res, ATTRIBUTE_DIRECTED_SALE_OFFER_JSON),
        Some("{}")
    );

    // Classic liquidate with no stored offer: attribute is omitted.
    let (mut deps, env) = setup_liquidatable_borrower();
    let res = liquidate(&mut deps, &env, OWNER, 374, seize(455)).unwrap();
    assert_eq!(opt_attr(&res, ATTRIBUTE_DIRECTED_SALE_OFFER_JSON), None);
}

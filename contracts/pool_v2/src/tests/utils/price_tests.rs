//! Unit tests for pool_v2 utils/price.rs.
//!
//! Oracle query functions require a mocked querier returning `PriceMapResponse`.
//! Successful paths for `get_price_from_oracle` / `get_asset_prices_for_borrower` use a mocked oracle;
//! `expiration_epoch_seconds` is derived from [`cosmwasm_std::testing::mock_env`] block time (`setup_instantiated`).

use crate::model::collateral::BorrowerCollateralV1;
use crate::model::error::ContractError;
use crate::model::DEFAULT_MAX_LIQUIDATION_STALENESS_SECONDS;
use crate::storage::{get_contract_state_v1, set_borrower_collateral};
use crate::tests::fixtures::{fresh_oracle_price, oracle_price_expired_for, stale_oracle_price};
use crate::tests::query::common::{setup_instantiated, ORACLE, SOME_USER};
use crate::utils::{
    drop_unpriceable_collateral, drop_unpriceable_collateral_allowing_stale_lending,
    drop_unpriceable_for_liquidation, drop_unpriceable_for_liquidation_allowing_stale_lending,
    get_asset_prices_for_borrower, get_asset_prices_for_liquidation, get_price_from_oracle,
};
use cosmwasm_std::{
    from_json, to_json_binary, Addr, ContractResult, Decimal256, QuerierResult, SystemError,
    SystemResult, WasmQuery,
};
use democratized_prime_lib::price_oracle::model::AssetPriceResponseV1;
use democratized_prime_lib::price_oracle::model::PriceMapResponse;
use democratized_prime_lib::price_oracle::msg::query::QueryMsg as PriceOracleQueryMsg;
use provwasm_mocks::mock_provenance_dependencies;
use std::collections::{BTreeMap, HashMap};

/// Without mocking the oracle, `get_price_from_oracle` fails (querier has no wasm handler for the oracle).
#[test]
fn get_price_from_oracle_fails_when_oracle_not_mocked() {
    let deps = mock_provenance_dependencies();
    let oracle = Addr::unchecked("oracle");
    let assets = vec!["lend".to_string(), "btc".to_string()];

    let err = get_price_from_oracle(&deps.as_ref().querier, &oracle, &assets, false).unwrap_err();

    match &err {
        ContractError::Std(_) => {}
        _ => panic!(
            "expected Std error from querier when oracle not mocked, got {:?}",
            err
        ),
    }
}

/// Mock queries to the price oracle, returning the price fixture data given in [`prices`].
fn mock_price_oracle(
    deps: &mut cosmwasm_std::OwnedDeps<
        cosmwasm_std::MemoryStorage,
        cosmwasm_std::testing::MockApi,
        provwasm_mocks::MockProvenanceQuerier,
    >,
    prices: HashMap<String, AssetPriceResponseV1>,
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
    deps.querier.mock_querier.update_wasm(handler);
}

const LENDING_DENOM: &str = "uylds.fcc";

fn borrower_collateral_with_two_assets() -> BorrowerCollateralV1 {
    let mut amounts = BTreeMap::new();
    amounts.insert("asset.one".to_string(), 1u128);
    amounts.insert("asset.two".to_string(), 1u128);
    BorrowerCollateralV1 { amounts }
}

#[test]
fn drop_unpriceable_collateral_keeps_fresh_lending_and_drops_stale_zero_collateral() {
    let (_deps, env) = setup_instantiated();
    let mut prices: PriceMapResponse = HashMap::new();
    prices.insert(
        LENDING_DENOM.to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.fresh".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.stale".to_string(),
        stale_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.zero".to_string(),
        fresh_oracle_price(Decimal256::zero(), env.block.time),
    );

    drop_unpriceable_collateral(&mut prices, LENDING_DENOM, &env.block.time).unwrap();

    assert!(prices.contains_key(LENDING_DENOM));
    assert!(prices.contains_key("asset.fresh"));
    assert!(!prices.contains_key("asset.stale"));
    assert!(!prices.contains_key("asset.zero"));
}

#[test]
fn drop_unpriceable_collateral_errors_on_stale_lending_without_mutating_prices() {
    let (_deps, env) = setup_instantiated();
    let mut prices: PriceMapResponse = HashMap::new();
    prices.insert(
        LENDING_DENOM.to_string(),
        stale_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.stale".to_string(),
        stale_oracle_price(Decimal256::one(), env.block.time),
    );
    let before = prices.clone();

    let err = drop_unpriceable_collateral(&mut prices, LENDING_DENOM, &env.block.time).unwrap_err();

    match &err {
        ContractError::StalePriceDataError { asset_id, .. } => {
            assert_eq!(asset_id, LENDING_DENOM);
        }
        _ => panic!("expected StalePriceDataError, got {:?}", err),
    }
    assert_eq!(prices, before);
}

#[test]
fn drop_unpriceable_collateral_allowing_stale_lending_removes_stale_lending_and_filters_collateral()
{
    let (_deps, env) = setup_instantiated();
    let mut prices: PriceMapResponse = HashMap::new();
    prices.insert(
        LENDING_DENOM.to_string(),
        stale_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.fresh".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.stale".to_string(),
        stale_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.zero".to_string(),
        fresh_oracle_price(Decimal256::zero(), env.block.time),
    );

    let lending_stale = drop_unpriceable_collateral_allowing_stale_lending(
        &mut prices,
        LENDING_DENOM,
        &env.block.time,
    )
    .unwrap();

    assert!(lending_stale);
    assert!(!prices.contains_key(LENDING_DENOM));
    assert!(prices.contains_key("asset.fresh"));
    assert!(!prices.contains_key("asset.stale"));
    assert!(!prices.contains_key("asset.zero"));
}

#[test]
fn drop_unpriceable_collateral_missing_lending_denom_returns_not_found() {
    let (_deps, env) = setup_instantiated();
    let mut prices: PriceMapResponse = HashMap::new();
    prices.insert(
        "asset.one".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );

    for err in [
        drop_unpriceable_collateral(&mut prices, LENDING_DENOM, &env.block.time).unwrap_err(),
        drop_unpriceable_collateral_allowing_stale_lending(
            &mut prices,
            LENDING_DENOM,
            &env.block.time,
        )
        .unwrap_err(),
    ] {
        match &err {
            ContractError::NotFoundError { message } => {
                assert!(message.contains(LENDING_DENOM));
            }
            _ => panic!("expected NotFoundError, got {:?}", err),
        }
    }
}

#[test]
fn drop_unpriceable_for_liquidation_succeeds_when_lending_within_staleness_bound() {
    let (deps, env) = setup_instantiated();
    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    let collateral = borrower_collateral_with_two_assets();

    let mut prices: PriceMapResponse = HashMap::new();
    prices.insert(
        LENDING_DENOM.to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.one".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.two".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );

    let result =
        drop_unpriceable_for_liquidation(prices.clone(), &env.block.time, &contract, &collateral)
            .unwrap();

    assert!(result.prices.contains_key(LENDING_DENOM));

    let (result, lending_too_old) = drop_unpriceable_for_liquidation_allowing_stale_lending(
        prices,
        &env.block.time,
        &contract,
        &collateral,
    )
    .unwrap();
    assert!(!lending_too_old);
    assert!(result.prices.contains_key(LENDING_DENOM));
}

#[test]
fn drop_unpriceable_for_liquidation_errors_when_lending_beyond_staleness_bound() {
    let (deps, env) = setup_instantiated();
    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    let collateral = borrower_collateral_with_two_assets();

    let mut prices: PriceMapResponse = HashMap::new();
    prices.insert(
        LENDING_DENOM.to_string(),
        oracle_price_expired_for(
            Decimal256::one(),
            env.block.time,
            DEFAULT_MAX_LIQUIDATION_STALENESS_SECONDS + 1,
        ),
    );
    prices.insert(
        "asset.one".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );

    let err = drop_unpriceable_for_liquidation(prices, &env.block.time, &contract, &collateral)
        .unwrap_err();

    match &err {
        ContractError::StalePriceDataError { asset_id, .. } => {
            assert_eq!(asset_id, LENDING_DENOM);
        }
        _ => panic!("expected StalePriceDataError, got {:?}", err),
    }
}

#[test]
fn drop_unpriceable_for_liquidation_allowing_stale_lending_removes_lending_and_classifies_collateral(
) {
    let (deps, env) = setup_instantiated();
    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    let collateral = borrower_collateral_with_two_assets();

    let mut prices: PriceMapResponse = HashMap::new();
    prices.insert(
        LENDING_DENOM.to_string(),
        oracle_price_expired_for(
            Decimal256::one(),
            env.block.time,
            DEFAULT_MAX_LIQUIDATION_STALENESS_SECONDS + 1,
        ),
    );
    prices.insert(
        "asset.one".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.two".to_string(),
        oracle_price_expired_for(
            Decimal256::one(),
            env.block.time,
            DEFAULT_MAX_LIQUIDATION_STALENESS_SECONDS + 1,
        ),
    );

    let (result, lending_too_old) = drop_unpriceable_for_liquidation_allowing_stale_lending(
        prices,
        &env.block.time,
        &contract,
        &collateral,
    )
    .unwrap();

    assert!(lending_too_old);
    assert!(!result.prices.contains_key(LENDING_DENOM));
    assert!(result.prices.contains_key("asset.one"));
    assert!(!result.prices.contains_key("asset.two"));
    assert!(result.unpriceable.contains("asset.two"));
    assert_eq!(
        result
            .unpriceable_last_known
            .get("asset.two")
            .unwrap()
            .display_price_usd,
        Decimal256::one()
    );
}

#[test]
fn drop_unpriceable_for_liquidation_missing_lending_denom_returns_not_found() {
    let (deps, env) = setup_instantiated();
    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    let collateral = borrower_collateral_with_two_assets();

    let mut prices: PriceMapResponse = HashMap::new();
    prices.insert(
        "asset.one".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );

    for err in [
        drop_unpriceable_for_liquidation(prices.clone(), &env.block.time, &contract, &collateral)
            .unwrap_err(),
        drop_unpriceable_for_liquidation_allowing_stale_lending(
            prices,
            &env.block.time,
            &contract,
            &collateral,
        )
        .unwrap_err(),
    ] {
        match &err {
            ContractError::NotFoundError { message } => {
                assert!(message.contains(LENDING_DENOM));
            }
            _ => panic!("expected NotFoundError, got {:?}", err),
        }
    }
}

#[test]
fn get_asset_prices_for_borrower_succeeds_when_prices_fresh() {
    let (mut deps, env) = setup_instantiated();
    let mut amounts = BTreeMap::new();
    amounts.insert("asset.one".to_string(), 1u128);
    let collateral = BorrowerCollateralV1 { amounts };
    set_borrower_collateral(deps.as_mut().storage, SOME_USER, &collateral).unwrap();

    let mut prices = HashMap::new();
    prices.insert(
        "uylds.fcc".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.one".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    mock_price_oracle(&mut deps, prices);

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();

    let result = get_asset_prices_for_borrower(
        &deps.as_ref().querier,
        &env.block.time,
        &contract,
        &collateral,
    );
    assert!(result.is_ok());
}

#[test]
fn get_asset_prices_for_borrower_omits_stale_collateral() {
    let (mut deps, env) = setup_instantiated();
    let mut amounts = BTreeMap::new();
    amounts.insert("asset.one".to_string(), 1u128);
    let collateral = BorrowerCollateralV1 { amounts };
    set_borrower_collateral(deps.as_mut().storage, SOME_USER, &collateral).unwrap();

    let mut prices = HashMap::new();
    prices.insert(
        "uylds.fcc".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.one".to_string(),
        stale_oracle_price(Decimal256::one(), env.block.time),
    );
    mock_price_oracle(&mut deps, prices);

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();

    let result = get_asset_prices_for_borrower(
        &deps.as_ref().querier,
        &env.block.time,
        &contract,
        &collateral,
    )
    .unwrap();

    assert!(result.contains_key("uylds.fcc"));
    assert!(!result.contains_key("asset.one"));
}

#[test]
fn get_asset_prices_for_borrower_fails_when_lending_denom_is_stale() {
    let (mut deps, env) = setup_instantiated();
    let mut amounts = BTreeMap::new();
    amounts.insert("asset.one".to_string(), 1u128);
    let collateral = BorrowerCollateralV1 { amounts };
    set_borrower_collateral(deps.as_mut().storage, SOME_USER, &collateral).unwrap();

    let mut prices = HashMap::new();
    prices.insert(
        "uylds.fcc".to_string(),
        stale_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.one".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    mock_price_oracle(&mut deps, prices);

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    let err = get_asset_prices_for_borrower(
        &deps.as_ref().querier,
        &env.block.time,
        &contract,
        &collateral,
    )
    .unwrap_err();

    match &err {
        ContractError::StalePriceDataError { asset_id, .. } => {
            assert_eq!(asset_id, "uylds.fcc");
        }
        _ => panic!("expected StalePriceDataError, got {:?}", err),
    }
}

#[test]
fn get_asset_prices_for_liquidation_keeps_stale_collateral_last_known() {
    let (mut deps, env) = setup_instantiated();
    let mut amounts = BTreeMap::new();
    amounts.insert("asset.one".to_string(), 1u128);
    amounts.insert("asset.two".to_string(), 1u128);
    let collateral = BorrowerCollateralV1 { amounts };
    set_borrower_collateral(deps.as_mut().storage, SOME_USER, &collateral).unwrap();

    let mut prices = HashMap::new();
    prices.insert(
        "uylds.fcc".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.one".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.two".to_string(),
        stale_oracle_price(Decimal256::one(), env.block.time),
    );
    mock_price_oracle(&mut deps, prices);

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    let result = get_asset_prices_for_liquidation(
        &deps.as_ref().querier,
        &env.block.time,
        &contract,
        &collateral,
    )
    .unwrap();

    assert_eq!(
        result.prices.get("asset.one").unwrap().display_price_usd,
        Decimal256::one()
    );
    assert_eq!(
        result.prices.get("asset.two").unwrap().display_price_usd,
        Decimal256::one()
    );
    assert_eq!(
        result.prices.get("uylds.fcc").unwrap().display_price_usd,
        Decimal256::one()
    );
    assert!(result.unpriceable.is_empty());
}

#[test]
fn get_asset_prices_for_liquidation_marks_missing_collateral_unpriceable() {
    let (mut deps, env) = setup_instantiated();
    let mut amounts = BTreeMap::new();
    amounts.insert("asset.one".to_string(), 1u128);
    amounts.insert("asset.two".to_string(), 1u128);
    let collateral = BorrowerCollateralV1 { amounts };
    set_borrower_collateral(deps.as_mut().storage, SOME_USER, &collateral).unwrap();

    let mut prices = HashMap::new();
    prices.insert(
        "uylds.fcc".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.one".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    mock_price_oracle(&mut deps, prices);

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    let result = get_asset_prices_for_liquidation(
        &deps.as_ref().querier,
        &env.block.time,
        &contract,
        &collateral,
    )
    .unwrap();

    assert_eq!(
        result.prices.get("asset.one").unwrap().display_price_usd,
        Decimal256::one()
    );
    assert!(!result.prices.contains_key("asset.two"));
    assert!(result.unpriceable.contains("asset.two"));
    assert!(!result.unpriceable_last_known.contains_key("asset.two"));
}

#[test]
fn get_asset_prices_for_liquidation_marks_zero_price_collateral_unpriceable() {
    let (mut deps, env) = setup_instantiated();
    let mut amounts = BTreeMap::new();
    amounts.insert("asset.one".to_string(), 1u128);
    amounts.insert("asset.two".to_string(), 1u128);
    let collateral = BorrowerCollateralV1 { amounts };
    set_borrower_collateral(deps.as_mut().storage, SOME_USER, &collateral).unwrap();

    let mut prices = HashMap::new();
    prices.insert(
        "uylds.fcc".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.one".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.two".to_string(),
        fresh_oracle_price(Decimal256::zero(), env.block.time),
    );
    mock_price_oracle(&mut deps, prices);

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    let result = get_asset_prices_for_liquidation(
        &deps.as_ref().querier,
        &env.block.time,
        &contract,
        &collateral,
    )
    .unwrap();

    assert!(result.prices.contains_key("asset.one"));
    assert!(!result.prices.contains_key("asset.two"));
    assert!(result.unpriceable.contains("asset.two"));
    assert!(
        !result.unpriceable_last_known.contains_key("asset.two"),
        "a zero quote is as uninformative as a missing one"
    );
}

#[test]
fn get_asset_prices_for_liquidation_uses_stale_lending_denom_last_known() {
    let (mut deps, env) = setup_instantiated();
    let mut amounts = BTreeMap::new();
    amounts.insert("asset.one".to_string(), 1u128);
    let collateral = BorrowerCollateralV1 { amounts };
    set_borrower_collateral(deps.as_mut().storage, SOME_USER, &collateral).unwrap();

    let mut prices = HashMap::new();
    prices.insert(
        "uylds.fcc".to_string(),
        stale_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.one".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    mock_price_oracle(&mut deps, prices);

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    let result = get_asset_prices_for_liquidation(
        &deps.as_ref().querier,
        &env.block.time,
        &contract,
        &collateral,
    )
    .unwrap();

    assert_eq!(
        result.prices.get("uylds.fcc").unwrap().display_price_usd,
        Decimal256::one()
    );
}

#[test]
fn get_asset_prices_for_liquidation_marks_beyond_bound_collateral_unpriceable() {
    let (mut deps, env) = setup_instantiated();
    let mut amounts = BTreeMap::new();
    amounts.insert("asset.one".to_string(), 1u128);
    amounts.insert("asset.two".to_string(), 1u128);
    let collateral = BorrowerCollateralV1 { amounts };
    set_borrower_collateral(deps.as_mut().storage, SOME_USER, &collateral).unwrap();

    let mut prices = HashMap::new();
    prices.insert(
        "uylds.fcc".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.one".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.two".to_string(),
        oracle_price_expired_for(
            Decimal256::one(),
            env.block.time,
            DEFAULT_MAX_LIQUIDATION_STALENESS_SECONDS + 1,
        ),
    );
    mock_price_oracle(&mut deps, prices);

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    let result = get_asset_prices_for_liquidation(
        &deps.as_ref().querier,
        &env.block.time,
        &contract,
        &collateral,
    )
    .unwrap();

    assert!(result.prices.contains_key("asset.one"));
    assert!(!result.prices.contains_key("asset.two"));
    assert!(result.unpriceable.contains("asset.two"));
    assert_eq!(
        result
            .unpriceable_last_known
            .get("asset.two")
            .unwrap()
            .display_price_usd,
        Decimal256::one()
    );
}

#[test]
fn get_asset_prices_for_liquidation_ignores_zero_amount_unpriceable_holdings() {
    let (mut deps, env) = setup_instantiated();
    let mut amounts = BTreeMap::new();
    amounts.insert("asset.one".to_string(), 1u128);
    amounts.insert("asset.two".to_string(), 0u128);
    let collateral = BorrowerCollateralV1 { amounts };
    set_borrower_collateral(deps.as_mut().storage, SOME_USER, &collateral).unwrap();

    let mut prices = HashMap::new();
    prices.insert(
        "uylds.fcc".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.one".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.two".to_string(),
        oracle_price_expired_for(
            Decimal256::one(),
            env.block.time,
            DEFAULT_MAX_LIQUIDATION_STALENESS_SECONDS + 1,
        ),
    );
    mock_price_oracle(&mut deps, prices);

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    let result = get_asset_prices_for_liquidation(
        &deps.as_ref().querier,
        &env.block.time,
        &contract,
        &collateral,
    )
    .unwrap();

    assert!(result.unpriceable.is_empty());
    assert!(result.unpriceable_last_known.is_empty());
}

#[test]
fn get_asset_prices_for_liquidation_fails_when_lending_denom_is_missing() {
    let (mut deps, env) = setup_instantiated();
    let mut amounts = BTreeMap::new();
    amounts.insert("asset.one".to_string(), 1u128);
    let collateral = BorrowerCollateralV1 { amounts };
    set_borrower_collateral(deps.as_mut().storage, SOME_USER, &collateral).unwrap();

    let mut prices = HashMap::new();
    prices.insert(
        "asset.one".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    mock_price_oracle(&mut deps, prices);

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    let err = get_asset_prices_for_liquidation(
        &deps.as_ref().querier,
        &env.block.time,
        &contract,
        &collateral,
    )
    .unwrap_err();

    match &err {
        ContractError::NotFoundError { message } => {
            assert!(message.contains("uylds.fcc"));
        }
        _ => panic!("expected NotFoundError, got {:?}", err),
    }
}

#[test]
fn get_asset_prices_for_liquidation_fails_when_lending_denom_beyond_bound() {
    let (mut deps, env) = setup_instantiated();
    let mut amounts = BTreeMap::new();
    amounts.insert("asset.one".to_string(), 1u128);
    let collateral = BorrowerCollateralV1 { amounts };
    set_borrower_collateral(deps.as_mut().storage, SOME_USER, &collateral).unwrap();

    let mut prices = HashMap::new();
    prices.insert(
        "uylds.fcc".to_string(),
        oracle_price_expired_for(
            Decimal256::one(),
            env.block.time,
            DEFAULT_MAX_LIQUIDATION_STALENESS_SECONDS + 1,
        ),
    );
    prices.insert(
        "asset.one".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    mock_price_oracle(&mut deps, prices);

    let contract = get_contract_state_v1(deps.as_ref().storage).unwrap();
    let err = get_asset_prices_for_liquidation(
        &deps.as_ref().querier,
        &env.block.time,
        &contract,
        &collateral,
    )
    .unwrap_err();

    match &err {
        ContractError::StalePriceDataError { asset_id, .. } => {
            assert_eq!(asset_id, "uylds.fcc");
        }
        _ => panic!("expected StalePriceDataError, got {:?}", err),
    }
}

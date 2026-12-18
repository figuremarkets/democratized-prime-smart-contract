//! Tests for GetBorrowerPosition query (debt, collateral, value, LTV, health).

use crate::contract::query;
use crate::model::error::{ContractError, QueryError};
use crate::model::{BorrowerCollateralV1, ReserveStateV1};
use crate::msg::QueryMsg;
use crate::storage::{
    get_reserve_state_v1, set_borrower_collateral, set_reserve_state_v1, set_scaled_borrow,
};
use crate::tests::fixtures::{fresh_oracle_price, oracle_price_expired_for, stale_oracle_price};
use crate::tests::query::common::{setup_instantiated, ORACLE, SOME_USER};
use cosmwasm_std::{
    from_json, to_json_binary, ContractResult, Decimal256, QuerierResult, SystemError,
    SystemResult, WasmQuery,
};
use democratized_prime_lib::price_oracle::model::AssetPriceResponseV1;
use democratized_prime_lib::price_oracle::msg::query::QueryMsg as PriceOracleQueryMsg;
use std::collections::HashMap;
use std::str::FromStr;

fn set_oracle_prices(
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

#[test]
fn get_borrower_position_zero_when_no_borrow() {
    let (deps, env) = setup_instantiated();
    let bin = query(
        deps.as_ref(),
        env,
        QueryMsg::GetBorrowerPosition {
            address: SOME_USER.to_string(),
            allow_stale_lending_price: None,
        },
    )
    .expect("query should succeed");
    let res: serde_json::Value = from_json(bin).expect("decode GetBorrowerPosition response");
    assert_eq!(res["address"], SOME_USER);
    assert_eq!(res["scaled_borrow"].as_str(), Some("0"));
    assert_eq!(res["underlying_debt"].as_str(), Some("0"));
    assert_eq!(res["underlying_debt_display"].as_str(), Some("0.000000"));
    assert_eq!(res["lending_denom"]["n"].as_str(), Some("uylds.fcc"));
    assert_eq!(res["lending_denom"]["p"].as_u64(), Some(6));
    assert!(res["collateral"].as_array().unwrap().is_empty());
    assert_eq!(res["collateral_value_usd"].as_str(), Some("0"));
    assert_eq!(res["loan_to_value"].as_str(), Some("0"));
    assert_eq!(res["health"].as_str(), Some("healthy"));
    assert_eq!(res["liquidation_ltv"].as_str(), Some("0"));
    assert_eq!(res["liquidation_health"].as_str(), Some("healthy"));
    assert!(res["unpriceable_collateral"].as_array().unwrap().is_empty());
    assert!(res["liquidation_unpriceable_collateral"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn get_borrower_position_returns_scaled_and_underlying() {
    let (mut deps, env) = setup_instantiated();
    let borrower = "tp1tkn2dwfkx7pmjr2rtgqhtrudsv7h8w2tj6eesv";
    let scaled = 1_000_000u128;
    set_scaled_borrow(deps.as_mut().storage, borrower, scaled).expect("set scaled borrow");
    let reserve = get_reserve_state_v1(deps.as_ref().storage).unwrap();
    set_reserve_state_v1(
        deps.as_mut().storage,
        &ReserveStateV1 {
            borrow_index: Decimal256::from_str("1.05").unwrap(),
            ..reserve
        },
    )
    .expect("update reserve");
    let bin = query(
        deps.as_ref(),
        env,
        QueryMsg::GetBorrowerPosition {
            address: borrower.to_string(),
            allow_stale_lending_price: None,
        },
    )
    .expect("query should succeed");
    let res: serde_json::Value = from_json(bin).expect("decode GetBorrowerPosition response");
    assert_eq!(res["address"], borrower);
    assert_eq!(res["scaled_borrow"].as_str(), Some("1000000"));
    assert_eq!(res["underlying_debt"].as_str(), Some("1050000"));
    assert_eq!(res["underlying_debt_display"].as_str(), Some("1.050000"));
    assert!(res["collateral"].as_array().unwrap().is_empty());
    assert_eq!(res["health"].as_str(), Some("no_collateral"));
    assert_eq!(res["liquidation_ltv"].as_str(), Some("0"));
    assert_eq!(res["liquidation_health"].as_str(), Some("no_collateral"));
    assert!(res["unpriceable_collateral"].as_array().unwrap().is_empty());
    assert!(res["liquidation_unpriceable_collateral"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn get_borrower_position_fails_invalid_address() {
    let (deps, env) = setup_instantiated();
    let err = query(
        deps.as_ref(),
        env,
        QueryMsg::GetBorrowerPosition {
            address: "not-a-valid-address".to_string(),
            allow_stale_lending_price: None,
        },
    )
    .unwrap_err();
    match &err {
        QueryError::Std(_) => {}
        _ => panic!(
            "expected Std error from addr_validate for invalid address, got {:?}",
            err
        ),
    }
}

#[test]
fn get_borrower_position_fails_when_oracle_returns_stale_price() {
    let (mut deps, env) = setup_instantiated();
    let mut amounts = std::collections::BTreeMap::new();
    amounts.insert("asset.one".to_string(), 10u128);
    set_borrower_collateral(
        deps.as_mut().storage,
        SOME_USER,
        &BorrowerCollateralV1 { amounts },
    )
    .expect("set borrower collateral");

    let mut prices = HashMap::new();
    prices.insert(
        "uylds.fcc".to_string(),
        stale_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.one".to_string(),
        stale_oracle_price(Decimal256::one(), env.block.time),
    );
    set_oracle_prices(&mut deps, prices);

    let err = query(
        deps.as_ref(),
        env,
        QueryMsg::GetBorrowerPosition {
            address: SOME_USER.to_string(),
            allow_stale_lending_price: None,
        },
    )
    .unwrap_err();

    match &err {
        QueryError::Contract(ContractError::StalePriceDataError { .. }) => {}
        _ => panic!(
            "expected StalePriceDataError wrapped in QueryError, got {:?}",
            err
        ),
    }
}

/// Stale/missing collateral no longer fails the query. Those denoms stay in `collateral`
/// and are named in `unpriceable_collateral`; only priced assets contribute to USD/LTV.
#[test]
fn get_borrower_position_lists_unpriceable_collateral_omitted_from_usd() {
    let (mut deps, env) = setup_instantiated();
    let mut amounts = std::collections::BTreeMap::new();
    amounts.insert("asset.one".to_string(), 10u128);
    amounts.insert("asset.two".to_string(), 10u128);
    set_borrower_collateral(
        deps.as_mut().storage,
        SOME_USER,
        &BorrowerCollateralV1 { amounts },
    )
    .expect("set borrower collateral");

    let mut prices = HashMap::new();
    prices.insert(
        "uylds.fcc".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.one".to_string(),
        stale_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.two".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    set_oracle_prices(&mut deps, prices);

    let bin = query(
        deps.as_ref(),
        env,
        QueryMsg::GetBorrowerPosition {
            address: SOME_USER.to_string(),
            allow_stale_lending_price: None,
        },
    )
    .expect("query should succeed when only some collateral is stale");
    let res: serde_json::Value = from_json(bin).expect("decode GetBorrowerPosition response");

    let coll = res["collateral"].as_array().unwrap();
    assert_eq!(coll.len(), 2);
    let by_id = |id: &str| {
        coll.iter()
            .find(|c| c["asset_id"] == id)
            .unwrap_or_else(|| panic!("missing {}", id))
    };
    assert_eq!(by_id("asset.one")["satisfiable"], false);
    assert_eq!(by_id("asset.two")["satisfiable"], true);
    let unpriceable = res["unpriceable_collateral"].as_array().unwrap();
    assert_eq!(unpriceable.len(), 1);
    assert_eq!(unpriceable[0].as_str(), Some("asset.one"));
    // asset.two at $1, not in supported list → haircut 100%; 10 units = $10.
    assert_eq!(res["collateral_value_usd"].as_str(), Some("10"));
    assert_eq!(res["health"].as_str(), Some("healthy"));
    assert_eq!(res["loan_to_value"].as_str(), Some("0"));
    assert_eq!(res["liquidation_health"].as_str(), Some("healthy"));
    assert_eq!(res["liquidation_ltv"].as_str(), Some("0"));
    // Stale-within-grace: borrow-side unpriceable, still seizeable for Liquidate.
    assert!(res["liquidation_unpriceable_collateral"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(res["health_unknown_reason"].is_null());
}

/// Stale-but-within-grace collateral is omitted from borrow-side LTV (same as Borrow) and
/// kept for liquidation LTV (same as Liquidate).
#[test]
fn get_borrower_position_liquidation_ltv_keeps_stale_collateral_within_grace() {
    let (mut deps, env) = setup_instantiated();
    let mut amounts = std::collections::BTreeMap::new();
    amounts.insert("asset.one".to_string(), 1000u128);
    set_borrower_collateral(
        deps.as_mut().storage,
        SOME_USER,
        &BorrowerCollateralV1 { amounts },
    )
    .expect("set borrower collateral");
    set_scaled_borrow(deps.as_mut().storage, SOME_USER, 600u128).expect("set scaled borrow");

    let mut prices = HashMap::new();
    prices.insert(
        "uylds.fcc".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.one".to_string(),
        stale_oracle_price(Decimal256::one(), env.block.time),
    );
    set_oracle_prices(&mut deps, prices);

    let bin = query(
        deps.as_ref(),
        env,
        QueryMsg::GetBorrowerPosition {
            address: SOME_USER.to_string(),
            allow_stale_lending_price: None,
        },
    )
    .expect("query should succeed");
    let res: serde_json::Value = from_json(bin).expect("decode GetBorrowerPosition response");

    assert_eq!(res["unpriceable_collateral"].as_array().unwrap().len(), 1);
    assert_eq!(res["unpriceable_collateral"][0].as_str(), Some("asset.one"));
    assert!(res["liquidation_unpriceable_collateral"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(res["collateral_value_usd"].as_str(), Some("0"));
    assert_eq!(res["loan_to_value"].as_str(), Some("1"));
    assert_eq!(res["health"].as_str(), Some("liquidatable"));
    // 600 debt / (1000 × $1 × 80% haircut) = 0.75, at or below margin 0.80.
    assert_eq!(res["liquidation_ltv"].as_str(), Some("0.75"));
    assert_eq!(res["liquidation_health"].as_str(), Some("healthy"));
}

/// Past the liquidation last-known bound, both views omit the collateral.
#[test]
fn get_borrower_position_liquidation_ltv_drops_collateral_past_grace() {
    let (mut deps, env) = setup_instantiated();
    let mut amounts = std::collections::BTreeMap::new();
    amounts.insert("asset.one".to_string(), 1000u128);
    set_borrower_collateral(
        deps.as_mut().storage,
        SOME_USER,
        &BorrowerCollateralV1 { amounts },
    )
    .expect("set borrower collateral");
    set_scaled_borrow(deps.as_mut().storage, SOME_USER, 600u128).expect("set scaled borrow");

    let mut prices = HashMap::new();
    prices.insert(
        "uylds.fcc".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.one".to_string(),
        oracle_price_expired_for(Decimal256::one(), env.block.time, 3600),
    );
    set_oracle_prices(&mut deps, prices);

    let bin = query(
        deps.as_ref(),
        env,
        QueryMsg::GetBorrowerPosition {
            address: SOME_USER.to_string(),
            allow_stale_lending_price: None,
        },
    )
    .expect("query should succeed");
    let res: serde_json::Value = from_json(bin).expect("decode GetBorrowerPosition response");

    assert_eq!(res["loan_to_value"].as_str(), Some("1"));
    assert_eq!(res["health"].as_str(), Some("liquidatable"));
    assert_eq!(res["liquidation_ltv"].as_str(), Some("1"));
    assert_eq!(res["liquidation_health"].as_str(), Some("liquidatable"));
    let liq_unpriceable = res["liquidation_unpriceable_collateral"]
        .as_array()
        .unwrap();
    assert_eq!(liq_unpriceable.len(), 1);
    assert_eq!(liq_unpriceable[0].as_str(), Some("asset.one"));
}

#[test]
fn get_borrower_position_false_flag_fails_when_lending_price_is_stale() {
    let (mut deps, env) = setup_instantiated();
    let mut amounts = std::collections::BTreeMap::new();
    amounts.insert("asset.one".to_string(), 10u128);
    set_borrower_collateral(
        deps.as_mut().storage,
        SOME_USER,
        &BorrowerCollateralV1 { amounts },
    )
    .expect("set borrower collateral");

    let mut prices = HashMap::new();
    prices.insert(
        "uylds.fcc".to_string(),
        stale_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.one".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    set_oracle_prices(&mut deps, prices);

    let err = query(
        deps.as_ref(),
        env,
        QueryMsg::GetBorrowerPosition {
            address: SOME_USER.to_string(),
            allow_stale_lending_price: Some(false),
        },
    )
    .unwrap_err();

    match &err {
        QueryError::Contract(ContractError::StalePriceDataError { .. }) => {}
        _ => panic!(
            "expected StalePriceDataError wrapped in QueryError, got {:?}",
            err
        ),
    }
}

#[test]
fn get_borrower_position_allows_stale_lending_price_with_fresh_collateral() {
    let (mut deps, env) = setup_instantiated();
    let mut amounts = std::collections::BTreeMap::new();
    amounts.insert("asset.one".to_string(), 10u128);
    set_borrower_collateral(
        deps.as_mut().storage,
        SOME_USER,
        &BorrowerCollateralV1 { amounts },
    )
    .expect("set borrower collateral");
    set_scaled_borrow(deps.as_mut().storage, SOME_USER, 5u128).expect("set scaled borrow");

    let mut prices = HashMap::new();
    prices.insert(
        "uylds.fcc".to_string(),
        stale_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.one".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    set_oracle_prices(&mut deps, prices);

    let bin = query(
        deps.as_ref(),
        env,
        QueryMsg::GetBorrowerPosition {
            address: SOME_USER.to_string(),
            allow_stale_lending_price: Some(true),
        },
    )
    .expect("query should succeed when allow_stale_lending_price is true");
    let res: serde_json::Value = from_json(bin).expect("decode GetBorrowerPosition response");

    // asset.one at $1 with 80% haircut in supported_collateral_assets: 10 units = $8.
    assert_eq!(res["collateral_value_usd"].as_str(), Some("8"));
    assert!(res["unpriceable_collateral"].as_array().unwrap().is_empty());
    assert_eq!(res["health"].as_str(), Some("unknown"));
    assert_eq!(res["loan_to_value"].as_str(), Some("0"));
    let reason = res["health_unknown_reason"]
        .as_str()
        .expect("health_unknown_reason should be set");
    assert!(
        reason.contains("uylds.fcc"),
        "expected reason to name lending denom, got {:?}",
        reason
    );
}

#[test]
fn get_borrower_position_allows_stale_lending_price_and_drops_stale_collateral() {
    let (mut deps, env) = setup_instantiated();
    let mut amounts = std::collections::BTreeMap::new();
    amounts.insert("asset.one".to_string(), 10u128);
    amounts.insert("asset.two".to_string(), 10u128);
    set_borrower_collateral(
        deps.as_mut().storage,
        SOME_USER,
        &BorrowerCollateralV1 { amounts },
    )
    .expect("set borrower collateral");

    let mut prices = HashMap::new();
    prices.insert(
        "uylds.fcc".to_string(),
        stale_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.one".to_string(),
        stale_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.two".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    set_oracle_prices(&mut deps, prices);

    let bin = query(
        deps.as_ref(),
        env,
        QueryMsg::GetBorrowerPosition {
            address: SOME_USER.to_string(),
            allow_stale_lending_price: Some(true),
        },
    )
    .expect("query should succeed when allow_stale_lending_price is true");
    let res: serde_json::Value = from_json(bin).expect("decode GetBorrowerPosition response");

    let coll = res["collateral"].as_array().unwrap();
    let by_id = |id: &str| {
        coll.iter()
            .find(|c| c["asset_id"] == id)
            .unwrap_or_else(|| panic!("missing {}", id))
    };
    assert_eq!(by_id("asset.one")["satisfiable"], false);
    assert_eq!(by_id("asset.two")["satisfiable"], true);
    let unpriceable = res["unpriceable_collateral"].as_array().unwrap();
    assert_eq!(unpriceable.len(), 1);
    assert_eq!(unpriceable[0].as_str(), Some("asset.one"));
    assert_eq!(res["collateral_value_usd"].as_str(), Some("10"));
    assert_eq!(res["health"].as_str(), Some("unknown"));
    assert_eq!(res["loan_to_value"].as_str(), Some("0"));
}

#[test]
fn get_borrower_position_allows_stale_lending_price_past_liquidation_bound() {
    let (mut deps, env) = setup_instantiated();
    let mut amounts = std::collections::BTreeMap::new();
    amounts.insert("asset.one".to_string(), 1000u128);
    amounts.insert("asset.two".to_string(), 1000u128);
    set_borrower_collateral(
        deps.as_mut().storage,
        SOME_USER,
        &BorrowerCollateralV1 { amounts },
    )
    .expect("set borrower collateral");
    set_scaled_borrow(deps.as_mut().storage, SOME_USER, 600u128).expect("set scaled borrow");

    let mut prices = HashMap::new();
    prices.insert(
        "uylds.fcc".to_string(),
        oracle_price_expired_for(Decimal256::one(), env.block.time, 3600),
    );
    prices.insert(
        "asset.one".to_string(),
        oracle_price_expired_for(Decimal256::one(), env.block.time, 3600),
    );
    prices.insert(
        "asset.two".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    set_oracle_prices(&mut deps, prices);

    let bin = query(
        deps.as_ref(),
        env,
        QueryMsg::GetBorrowerPosition {
            address: SOME_USER.to_string(),
            allow_stale_lending_price: Some(true),
        },
    )
    .expect("query should succeed when allow_stale_lending_price is true");
    let res: serde_json::Value = from_json(bin).expect("decode GetBorrowerPosition response");

    assert_eq!(res["health"].as_str(), Some("unknown"));
    assert_eq!(res["loan_to_value"].as_str(), Some("0"));
    assert_eq!(res["liquidation_health"].as_str(), Some("unknown"));
    assert_eq!(res["liquidation_ltv"].as_str(), Some("0"));
    let liq_unpriceable = res["liquidation_unpriceable_collateral"]
        .as_array()
        .unwrap();
    assert_eq!(liq_unpriceable.len(), 1);
    assert_eq!(liq_unpriceable[0].as_str(), Some("asset.one"));
}

#[test]
fn get_borrower_position_allows_stale_lending_price_still_fails_when_lending_price_missing() {
    let (mut deps, env) = setup_instantiated();
    let mut amounts = std::collections::BTreeMap::new();
    amounts.insert("asset.one".to_string(), 10u128);
    set_borrower_collateral(
        deps.as_mut().storage,
        SOME_USER,
        &BorrowerCollateralV1 { amounts },
    )
    .expect("set borrower collateral");

    let mut prices = HashMap::new();
    prices.insert(
        "asset.one".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    set_oracle_prices(&mut deps, prices);

    let err = query(
        deps.as_ref(),
        env,
        QueryMsg::GetBorrowerPosition {
            address: SOME_USER.to_string(),
            allow_stale_lending_price: Some(true),
        },
    )
    .unwrap_err();

    match &err {
        QueryError::Contract(ContractError::NotFoundError { .. }) => {}
        _ => panic!("expected missing lending price error, got {:?}", err),
    }
}

#[test]
fn get_borrower_position_allows_stale_lending_price_matches_default_when_prices_fresh() {
    let (mut deps, env) = setup_instantiated();
    let mut amounts = std::collections::BTreeMap::new();
    amounts.insert("asset.one".to_string(), 1000u128);
    set_borrower_collateral(
        deps.as_mut().storage,
        SOME_USER,
        &BorrowerCollateralV1 { amounts },
    )
    .expect("set borrower collateral");
    set_scaled_borrow(deps.as_mut().storage, SOME_USER, 400u128).expect("set scaled borrow");

    let mut prices = HashMap::new();
    prices.insert(
        "uylds.fcc".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    prices.insert(
        "asset.one".to_string(),
        fresh_oracle_price(Decimal256::one(), env.block.time),
    );
    set_oracle_prices(&mut deps, prices);

    let default_bin = query(
        deps.as_ref(),
        env.clone(),
        QueryMsg::GetBorrowerPosition {
            address: SOME_USER.to_string(),
            allow_stale_lending_price: None,
        },
    )
    .expect("default query should succeed");
    let flag_bin = query(
        deps.as_ref(),
        env,
        QueryMsg::GetBorrowerPosition {
            address: SOME_USER.to_string(),
            allow_stale_lending_price: Some(true),
        },
    )
    .expect("flagged query should succeed");

    let default_res: serde_json::Value = from_json(default_bin).expect("decode default response");
    let flag_res: serde_json::Value = from_json(flag_bin).expect("decode flagged response");
    assert_eq!(flag_res, default_res);
}

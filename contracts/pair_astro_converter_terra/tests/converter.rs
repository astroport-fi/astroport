use cosmwasm_std::{
    coin, coins, to_json_binary, Addr, Binary, Deps, DepsMut, Empty, Env, MessageInfo, Response,
    StdResult, Uint128,
};
use cw_storage_plus::Item;

use astroport::asset::{Asset, AssetInfo, AssetInfoExt, PairInfo};
use astroport::factory::PairType;
use astroport::pair::{PoolResponse, SimulationResponse};
use astroport_pair_converter_terra::error::ContractError;
use astroport_pair_converter_terra::msg::{
    ConverterResponse, ExecuteMsg, InitParams, MigrateMsg, QueryMsg,
};
use astroport_test::cw_multi_test::{AppBuilder, BankSudo, Contract, ContractWrapper, Executor};
use astroport_test::modules::stargate::{MockStargate, StargateApp};

const OLD: &str = "ibc/8D8A7F7253615E5F76CB6252A1E1BD921D5EDB7BBAAF8913FB1C77FF125D9995";
const NEW: &str = "factory/satellite/astro";
const OWNER: &str = "satellite";
const GUARDIAN: &str = "guardian";
const CAP: u128 = 1_000_000;
/// The mock pair's LP token, a tokenfactory denom so its supply is the bank's
const LP: &str = "factory/pair/astroport/share";

#[cosmwasm_schema::cw_serde]
struct PairConfig {
    pair_info: PairInfo,
    factory_addr: Addr,
    // a field the converter doesn't know about, as real pairs have
    block_time_last: u64,
}

/// Stands in for the empty xyk pair the converter is migrated from
fn mock_pair() -> Box<dyn Contract<Empty>> {
    fn instantiate(
        deps: DepsMut,
        env: Env,
        _info: MessageInfo,
        asset_infos: Vec<AssetInfo>,
    ) -> StdResult<Response> {
        cw2::set_contract_version(deps.storage, "astroport-pair", "1.0.1")?;
        Item::new("config").save(
            deps.storage,
            &PairConfig {
                pair_info: PairInfo {
                    asset_infos,
                    contract_addr: env.contract.address,
                    liquidity_token: LP.to_string(),
                    pair_type: PairType::Xyk {},
                },
                factory_addr: Addr::unchecked("factory"),
                block_time_last: 0,
            },
        )?;
        Ok(Response::new())
    }
    fn execute(_: DepsMut, _: Env, _: MessageInfo, _: Empty) -> StdResult<Response> {
        Ok(Response::new())
    }
    fn query(_: Deps, _: Env, _: Empty) -> StdResult<Binary> {
        to_json_binary(&Empty {})
    }
    Box::new(ContractWrapper::new_with_empty(execute, instantiate, query))
}

fn converter_contract() -> Box<dyn Contract<Empty>> {
    Box::new(
        ContractWrapper::new_with_empty(
            astroport_pair_converter_terra::contract::execute,
            astroport_pair_converter_terra::contract::instantiate,
            astroport_pair_converter_terra::queries::query,
        )
        .with_migrate_empty(astroport_pair_converter_terra::contract::migrate),
    )
}

fn new_app() -> StargateApp {
    AppBuilder::new_custom()
        .with_stargate(MockStargate::default())
        .build(|_, _, _| {})
}

fn init_params(app: &StargateApp) -> InitParams {
    InitParams {
        owner: OWNER.to_string(),
        old_astro_denom: OLD.to_string(),
        new_astro_denom: NEW.to_string(),
        conversion_end: app.block_info().time.seconds() + 1000,
        max_convertible: CAP.into(),
        guardians: vec![GUARDIAN.to_string()],
    }
}

fn new_pair(app: &mut StargateApp, asset_infos: Vec<AssetInfo>) -> Addr {
    let code = app.store_code(mock_pair());
    app.instantiate_contract(
        code,
        Addr::unchecked("factory"),
        &asset_infos,
        &[],
        "pair",
        Some(OWNER.to_string()),
    )
    .unwrap()
}

fn astro_pair(app: &mut StargateApp) -> Addr {
    new_pair(app, vec![AssetInfo::native(OLD), AssetInfo::native(NEW)])
}

fn migrate(app: &mut StargateApp, pair: &Addr, init: Option<InitParams>) -> anyhow::Result<()> {
    let code = app.store_code(converter_contract());
    app.migrate_contract(
        Addr::unchecked(OWNER),
        pair.clone(),
        &MigrateMsg { init },
        code,
    )
    .map(|_| ())
}

fn setup() -> (StargateApp, Addr) {
    let mut app = new_app();
    let pair = astro_pair(&mut app);
    let params = init_params(&app);
    migrate(&mut app, &pair, Some(params)).unwrap();
    (app, pair)
}

fn mint(app: &mut StargateApp, to: &str, amount: u128, denom: &str) {
    app.sudo(
        BankSudo::Mint {
            to_address: to.to_string(),
            amount: coins(amount, denom),
        }
        .into(),
    )
    .unwrap();
}

fn supply(app: &StargateApp, denom: &str) -> u128 {
    app.wrap().query_supply(denom).unwrap().amount.u128()
}

fn balance(app: &StargateApp, addr: &str, denom: &str) -> u128 {
    app.wrap().query_balance(addr, denom).unwrap().amount.u128()
}

fn state(app: &StargateApp, converter: &Addr) -> ConverterResponse {
    app.wrap()
        .query_wasm_smart(converter, &QueryMsg::Converter {})
        .unwrap()
}

fn err(e: anyhow::Error) -> ContractError {
    e.downcast().unwrap()
}

fn exec(
    app: &mut StargateApp,
    sender: &str,
    converter: &Addr,
    msg: &ExecuteMsg,
    funds: &[cosmwasm_std::Coin],
) -> anyhow::Result<()> {
    app.execute_contract(Addr::unchecked(sender), converter.clone(), msg, funds)
        .map(|_| ())
}

fn swap_msg(amount: u128, to: Option<&str>) -> ExecuteMsg {
    ExecuteMsg::Swap {
        offer_asset: AssetInfo::native(OLD).with_balance(amount),
        ask_asset_info: Some(AssetInfo::native(NEW)),
        belief_price: None,
        max_spread: None,
        to: to.map(str::to_string),
    }
}

#[test]
fn converts_one_to_one_and_burns_the_old_astro() {
    let (mut app, converter) = setup();
    mint(&mut app, "user", 1_000, OLD);

    // the pair interface the router uses
    exec(
        &mut app,
        "user",
        &converter,
        &swap_msg(400, None),
        &coins(400, OLD),
    )
    .unwrap();
    assert_eq!(balance(&app, "user", NEW), 400);
    assert_eq!(balance(&app, "user", OLD), 600);
    assert_eq!(supply(&app, OLD), 600);
    assert_eq!(supply(&app, NEW), 400);

    // straight to someone else
    exec(
        &mut app,
        "user",
        &converter,
        &ExecuteMsg::Convert {
            receiver: Some("friend".to_string()),
        },
        &coins(600, OLD),
    )
    .unwrap();
    assert_eq!(balance(&app, "friend", NEW), 600);
    assert_eq!(supply(&app, OLD), 0);
    assert_eq!(supply(&app, NEW), 1_000);

    // nothing ever stays in the converter
    assert!(app
        .wrap()
        .query_all_balances(&converter)
        .unwrap()
        .is_empty());
    let state = state(&app, &converter);
    assert_eq!(state.total_converted.u128(), 1_000);
    assert_eq!(state.convertible.u128(), CAP - 1_000);
}

#[test]
fn only_old_astro_in_and_new_astro_out() {
    let (mut app, converter) = setup();
    mint(&mut app, "user", 1_000, OLD);
    mint(&mut app, "user", 1_000, NEW);
    mint(&mut app, "user", 1_000, "uluna");

    // no way back
    let back = ExecuteMsg::Swap {
        offer_asset: AssetInfo::native(NEW).with_balance(100u128),
        ask_asset_info: None,
        belief_price: None,
        max_spread: None,
        to: None,
    };
    assert!(matches!(
        err(exec(&mut app, "user", &converter, &back, &coins(100, NEW)).unwrap_err()),
        ContractError::AssetMismatch { .. }
    ));
    exec(
        &mut app,
        "user",
        &converter,
        &ExecuteMsg::Convert { receiver: None },
        &coins(100, NEW),
    )
    .unwrap_err();
    exec(
        &mut app,
        "user",
        &converter,
        &ExecuteMsg::Convert { receiver: None },
        &coins(100, "uluna"),
    )
    .unwrap_err();

    // the funds must be exactly the offer, and only the old ASTRO
    assert_eq!(
        err(exec(
            &mut app,
            "user",
            &converter,
            &swap_msg(100, None),
            &coins(99, OLD)
        )
        .unwrap_err()),
        ContractError::AmountMismatch {
            sent: 99u128.into(),
            offer: 100u128.into()
        }
    );
    exec(&mut app, "user", &converter, &swap_msg(100, None), &[]).unwrap_err();
    exec(
        &mut app,
        "user",
        &converter,
        &swap_msg(100, None),
        &[coin(100, OLD), coin(1, "uluna")],
    )
    .unwrap_err();

    // asking for anything but the new ASTRO
    let wrong_ask = ExecuteMsg::Swap {
        offer_asset: AssetInfo::native(OLD).with_balance(100u128),
        ask_asset_info: Some(AssetInfo::native("uluna")),
        belief_price: None,
        max_spread: None,
        to: None,
    };
    exec(&mut app, "user", &converter, &wrong_ask, &coins(100, OLD)).unwrap_err();

    assert_eq!(state(&app, &converter).total_converted.u128(), 0);
    assert_eq!(supply(&app, NEW), 1_000);
}

#[test]
fn honours_the_price_protection_of_a_swap() {
    let (mut app, converter) = setup();
    mint(&mut app, "user", 1_000, OLD);
    let swap = |belief_price: Option<&str>, max_spread: Option<&str>| ExecuteMsg::Swap {
        offer_asset: AssetInfo::native(OLD).with_balance(100u128),
        ask_asset_info: None,
        belief_price: belief_price.map(|p| p.parse().unwrap()),
        max_spread: max_spread.map(|p| p.parse().unwrap()),
        to: None,
    };
    let mut try_swap = |belief_price, max_spread| {
        exec(
            &mut app,
            "user",
            &converter,
            &swap(belief_price, max_spread),
            &coins(100, OLD),
        )
    };

    // one to one, or expecting less than that
    try_swap(Some("1"), None).unwrap();
    try_swap(Some("2"), Some("0")).unwrap();
    // expecting 200 for 100, or 1% more than one to one with the default 0.5% spread
    for (belief_price, max_spread) in [(Some("0.5"), Some("0.01")), (Some("0.99"), None)] {
        assert_eq!(
            err(try_swap(belief_price, max_spread).unwrap_err()),
            ContractError::MaxSpreadAssertion {}
        );
    }
    // what the router sends to skip the check on every hop but the last
    exec(
        &mut app,
        "user",
        &converter,
        &ExecuteMsg::Swap {
            offer_asset: AssetInfo::native(OLD).with_balance(100u128),
            ask_asset_info: Some(AssetInfo::native(NEW)),
            belief_price: Some(cosmwasm_std::Decimal::MAX),
            max_spread: None,
            to: None,
        },
        &coins(100, OLD),
    )
    .unwrap();
    // within the spread asked for
    try_swap(Some("0.99"), Some("0.02")).unwrap();
    // a spread no pair accepts, and a price of zero
    assert_eq!(
        err(try_swap(None, Some("0.51")).unwrap_err()),
        ContractError::MaxSpreadAssertion {}
    );
    try_swap(Some("0"), None).unwrap_err();

    assert_eq!(balance(&app, "user", NEW), 400);
}

#[test]
fn never_mints_past_the_cap() {
    let (mut app, converter) = setup();
    mint(&mut app, "user", CAP + 10, OLD);

    exec(
        &mut app,
        "user",
        &converter,
        &swap_msg(CAP - 5, None),
        &coins(CAP - 5, OLD),
    )
    .unwrap();
    assert_eq!(
        err(exec(
            &mut app,
            "user",
            &converter,
            &swap_msg(6, None),
            &coins(6, OLD)
        )
        .unwrap_err()),
        ContractError::CapExceeded {
            amount: 6u128.into(),
            left: 5u128.into()
        }
    );
    exec(
        &mut app,
        "user",
        &converter,
        &swap_msg(5, None),
        &coins(5, OLD),
    )
    .unwrap();
    exec(
        &mut app,
        "user",
        &converter,
        &swap_msg(1, None),
        &coins(1, OLD),
    )
    .unwrap_err();
    assert_eq!(supply(&app, NEW), CAP);

    // burning new ASTRO doesn't free up room to mint more
    exec(
        &mut app,
        "user",
        &converter,
        &ExecuteMsg::Burn {},
        &coins(100, NEW),
    )
    .unwrap();
    exec(
        &mut app,
        "user",
        &converter,
        &swap_msg(1, None),
        &coins(1, OLD),
    )
    .unwrap_err();

    // the owner can't set the cap below what is already out
    let lower = ExecuteMsg::UpdateConfig {
        conversion_end: None,
        max_convertible: Some((CAP - 1).into()),
        add_guardians: None,
        remove_guardians: None,
    };
    assert_eq!(
        err(exec(&mut app, OWNER, &converter, &lower, &[]).unwrap_err()),
        ContractError::CapBelowConverted {
            converted: CAP.into()
        }
    );
}

#[test]
fn closes_at_the_end() {
    let (mut app, converter) = setup();
    mint(&mut app, "user", 1_000, OLD);
    let end = state(&app, &converter).conversion_end;

    app.update_block(|b| b.time = b.time.plus_seconds(999));
    exec(
        &mut app,
        "user",
        &converter,
        &swap_msg(10, None),
        &coins(10, OLD),
    )
    .unwrap();

    app.update_block(|b| b.time = b.time.plus_seconds(1));
    assert_eq!(
        err(exec(
            &mut app,
            "user",
            &converter,
            &swap_msg(10, None),
            &coins(10, OLD)
        )
        .unwrap_err()),
        ContractError::Closed { end }
    );
    assert_eq!(state(&app, &converter).convertible.u128(), 0);

    // the owner can reopen by moving the end, but not to a time already gone
    let update = |end: u64| ExecuteMsg::UpdateConfig {
        conversion_end: Some(end),
        max_convertible: None,
        add_guardians: None,
        remove_guardians: None,
    };
    assert_eq!(
        err(exec(&mut app, OWNER, &converter, &update(end), &[]).unwrap_err()),
        ContractError::EndInThePast {}
    );
    assert_eq!(
        err(exec(&mut app, "user", &converter, &update(end + 500), &[]).unwrap_err()),
        ContractError::Unauthorized {}
    );
    exec(&mut app, OWNER, &converter, &update(end + 500), &[]).unwrap();
    exec(
        &mut app,
        "user",
        &converter,
        &swap_msg(10, None),
        &coins(10, OLD),
    )
    .unwrap();
}

#[test]
fn a_guardian_pauses_at_once_and_only_the_owner_unpauses() {
    let (mut app, converter) = setup();
    mint(&mut app, "user", 1_000, OLD);

    assert_eq!(
        err(exec(&mut app, "user", &converter, &ExecuteMsg::Pause {}, &[]).unwrap_err()),
        ContractError::Unauthorized {}
    );
    exec(&mut app, GUARDIAN, &converter, &ExecuteMsg::Pause {}, &[]).unwrap();
    assert!(state(&app, &converter).paused);
    assert_eq!(state(&app, &converter).convertible.u128(), 0);

    assert_eq!(
        err(exec(
            &mut app,
            "user",
            &converter,
            &swap_msg(10, None),
            &coins(10, OLD)
        )
        .unwrap_err()),
        ContractError::Paused {}
    );
    assert_eq!(
        err(exec(
            &mut app,
            "user",
            &converter,
            &ExecuteMsg::Convert { receiver: None },
            &coins(10, OLD)
        )
        .unwrap_err()),
        ContractError::Paused {}
    );
    app.wrap()
        .query_wasm_smart::<SimulationResponse>(
            &converter,
            &QueryMsg::Simulation {
                offer_asset: AssetInfo::native(OLD).with_balance(10u128),
                ask_asset_info: None,
            },
        )
        .unwrap_err();

    // burning still works while paused
    mint(&mut app, "user", 50, NEW);
    exec(
        &mut app,
        "user",
        &converter,
        &ExecuteMsg::Burn {},
        &coins(50, NEW),
    )
    .unwrap();

    assert_eq!(
        err(exec(&mut app, GUARDIAN, &converter, &ExecuteMsg::Unpause {}, &[]).unwrap_err()),
        ContractError::Unauthorized {}
    );
    exec(&mut app, OWNER, &converter, &ExecuteMsg::Unpause {}, &[]).unwrap();
    exec(
        &mut app,
        "user",
        &converter,
        &swap_msg(10, None),
        &coins(10, OLD),
    )
    .unwrap();

    // the owner can pause too, and swap guardians
    exec(&mut app, OWNER, &converter, &ExecuteMsg::Pause {}, &[]).unwrap();
    exec(&mut app, OWNER, &converter, &ExecuteMsg::Unpause {}, &[]).unwrap();
    exec(
        &mut app,
        OWNER,
        &converter,
        &ExecuteMsg::UpdateConfig {
            conversion_end: None,
            max_convertible: None,
            add_guardians: Some(vec!["guardian2".to_string(), "guardian2".to_string()]),
            remove_guardians: Some(vec![GUARDIAN.to_string()]),
        },
        &[],
    )
    .unwrap();
    assert_eq!(
        state(&app, &converter).guardians,
        vec![Addr::unchecked("guardian2")]
    );
    exec(&mut app, GUARDIAN, &converter, &ExecuteMsg::Pause {}, &[]).unwrap_err();
    exec(
        &mut app,
        "guardian2",
        &converter,
        &ExecuteMsg::Pause {},
        &[],
    )
    .unwrap();
}

#[test]
fn burns_new_astro_and_counts_it() {
    let (mut app, converter) = setup();
    mint(&mut app, "maker", 1_000, NEW);
    mint(&mut app, "maker", 1_000, OLD);

    exec(
        &mut app,
        "maker",
        &converter,
        &ExecuteMsg::Burn {},
        &coins(300, NEW),
    )
    .unwrap();
    assert_eq!(supply(&app, NEW), 700);
    assert_eq!(state(&app, &converter).total_burned.u128(), 300);

    // a plain transfer is burned by the next call, from anyone
    app.send_tokens(
        Addr::unchecked("maker"),
        converter.clone(),
        &coins(200, NEW),
    )
    .unwrap();
    exec(&mut app, "anyone", &converter, &ExecuteMsg::Burn {}, &[]).unwrap();
    assert_eq!(supply(&app, NEW), 500);
    assert_eq!(state(&app, &converter).total_burned.u128(), 500);

    // nothing to burn is fine; anything but the new ASTRO is refused
    exec(&mut app, "anyone", &converter, &ExecuteMsg::Burn {}, &[]).unwrap();
    exec(
        &mut app,
        "maker",
        &converter,
        &ExecuteMsg::Burn {},
        &coins(10, OLD),
    )
    .unwrap_err();
    assert_eq!(supply(&app, OLD), 1_000);
    assert_eq!(state(&app, &converter).total_converted.u128(), 0);
}

#[test]
fn looks_like_an_empty_pair() {
    let (app, converter) = setup();

    let pair: PairInfo = app
        .wrap()
        .query_wasm_smart(&converter, &QueryMsg::Pair {})
        .unwrap();
    assert_eq!(pair.contract_addr, converter);
    assert_eq!(
        pair.asset_infos,
        vec![AssetInfo::native(OLD), AssetInfo::native(NEW)]
    );

    // the owner a pair reports is the one that can act on the converter
    let config: astroport::pair::ConfigResponse = app
        .wrap()
        .query_wasm_smart(&converter, &QueryMsg::Config {})
        .unwrap();
    assert_eq!(config.owner, Addr::unchecked(OWNER));
    assert_eq!(config.factory_addr, Addr::unchecked("factory"));

    let pool: PoolResponse = app
        .wrap()
        .query_wasm_smart(&converter, &QueryMsg::Pool {})
        .unwrap();
    assert!(pool.total_share.is_zero());
    assert!(pool.assets.iter().all(|a| a.amount.is_zero()));
    let share: Vec<Asset> = app
        .wrap()
        .query_wasm_smart(
            &converter,
            &QueryMsg::Share {
                amount: Uint128::new(10),
            },
        )
        .unwrap();
    assert_eq!(share, pool.assets);

    let sim: SimulationResponse = app
        .wrap()
        .query_wasm_smart(
            &converter,
            &QueryMsg::Simulation {
                offer_asset: AssetInfo::native(OLD).with_balance(123u128),
                ask_asset_info: Some(AssetInfo::native(NEW)),
            },
        )
        .unwrap();
    assert_eq!(sim.return_amount.u128(), 123);
    assert!(sim.spread_amount.is_zero() && sim.commission_amount.is_zero());

    let rev: astroport::pair::ReverseSimulationResponse = app
        .wrap()
        .query_wasm_smart(
            &converter,
            &QueryMsg::ReverseSimulation {
                offer_asset_info: None,
                ask_asset: AssetInfo::native(NEW).with_balance(123u128),
            },
        )
        .unwrap();
    assert_eq!(rev.offer_amount.u128(), 123);

    // the wrong way round, and past the cap
    for query in [
        QueryMsg::Simulation {
            offer_asset: AssetInfo::native(NEW).with_balance(1u128),
            ask_asset_info: None,
        },
        QueryMsg::Simulation {
            offer_asset: AssetInfo::native(OLD).with_balance(CAP + 1),
            ask_asset_info: None,
        },
        QueryMsg::ReverseSimulation {
            offer_asset_info: None,
            ask_asset: AssetInfo::native(OLD).with_balance(1u128),
        },
    ] {
        app.wrap()
            .query_wasm_smart::<Empty>(&converter, &query)
            .unwrap_err();
    }
}

#[test]
fn only_an_empty_pair_of_both_astro_denoms_becomes_the_converter() {
    let mut app = new_app();

    // the settings are required
    let pair = astro_pair(&mut app);
    assert!(matches!(
        err(migrate(&mut app, &pair, None).unwrap_err()),
        ContractError::MigrationError { .. }
    ));

    // a pair of something else
    let other = new_pair(
        &mut app,
        vec![AssetInfo::native(OLD), AssetInfo::native("uluna")],
    );
    let params = init_params(&app);
    assert_eq!(
        err(migrate(&mut app, &other, Some(params.clone())).unwrap_err()),
        ContractError::WrongPairAssets {}
    );
    assert_eq!(
        err(migrate(
            &mut app,
            &pair,
            Some(InitParams {
                new_astro_denom: OLD.to_string(),
                ..params.clone()
            })
        )
        .unwrap_err()),
        ContractError::WrongPairAssets {}
    );

    // an end that has passed
    let now = app.block_info().time.seconds();
    assert_eq!(
        err(migrate(
            &mut app,
            &pair,
            Some(InitParams {
                conversion_end: now,
                ..params.clone()
            })
        )
        .unwrap_err()),
        ContractError::EndInThePast {}
    );

    // a pair with liquidity: its providers couldn't withdraw anymore
    mint(&mut app, "provider", 1_000, LP);
    assert_eq!(
        err(migrate(&mut app, &pair, Some(params.clone())).unwrap_err()),
        ContractError::PairHasLiquidity {
            supply: 1_000u128.into()
        }
    );
    app.execute(
        Addr::unchecked("provider"),
        cosmwasm_std::BankMsg::Burn {
            amount: coins(1_000, LP),
        }
        .into(),
    )
    .unwrap();

    // Coins sent to the pair to get in the way don't: the old ASTRO stays where it is and
    // isn't counted, the new ASTRO is burned by the next burn
    mint(&mut app, pair.as_str(), 5, NEW);
    mint(&mut app, pair.as_str(), 7, OLD);
    migrate(&mut app, &pair, Some(params.clone())).unwrap();
    assert_eq!(state(&app, &pair).total_converted.u128(), 0);
    exec(&mut app, "anyone", &pair, &ExecuteMsg::Burn {}, &[]).unwrap();
    assert_eq!(supply(&app, NEW), 0);
    assert_eq!(balance(&app, pair.as_str(), OLD), 7);
    mint(&mut app, "user", 10, OLD);
    exec(
        &mut app,
        "user",
        &pair,
        &swap_msg(10, None),
        &coins(10, OLD),
    )
    .unwrap();
    assert_eq!(balance(&app, "user", NEW), 10);
    assert_eq!(balance(&app, pair.as_str(), OLD), 7);

    // and it can't be instantiated on its own
    let code = app.store_code(converter_contract());
    app.instantiate_contract(code, Addr::unchecked(OWNER), &Empty {}, &[], "c", None)
        .unwrap_err();

    // once it is the converter, the same migration can't run again
    let pair = astro_pair(&mut app);
    migrate(&mut app, &pair, Some(params.clone())).unwrap();
    assert!(matches!(
        err(migrate(&mut app, &pair, Some(params)).unwrap_err()),
        ContractError::MigrationError { .. }
    ));
}

#[test]
fn owner_only_settings_and_ownership() {
    let (mut app, converter) = setup();

    let change_admin = ExecuteMsg::ChangeDenomAdmin {
        new_admin: "satellite".to_string(),
    };
    assert_eq!(
        err(exec(&mut app, GUARDIAN, &converter, &change_admin, &[]).unwrap_err()),
        ContractError::Unauthorized {}
    );
    exec(&mut app, OWNER, &converter, &change_admin, &[]).unwrap();

    exec(
        &mut app,
        "user",
        &converter,
        &ExecuteMsg::ProposeNewOwner {
            owner: "new_owner".to_string(),
            expires_in: 100,
        },
        &[],
    )
    .unwrap_err();
    exec(
        &mut app,
        OWNER,
        &converter,
        &ExecuteMsg::ProposeNewOwner {
            owner: "new_owner".to_string(),
            expires_in: 100,
        },
        &[],
    )
    .unwrap();
    exec(
        &mut app,
        "user",
        &converter,
        &ExecuteMsg::ClaimOwnership {},
        &[],
    )
    .unwrap_err();
    exec(
        &mut app,
        "new_owner",
        &converter,
        &ExecuteMsg::ClaimOwnership {},
        &[],
    )
    .unwrap();
    assert_eq!(state(&app, &converter).owner, Addr::unchecked("new_owner"));
    exec(&mut app, OWNER, &converter, &ExecuteMsg::Unpause {}, &[]).unwrap_err();
}

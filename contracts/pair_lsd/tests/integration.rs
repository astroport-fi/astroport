#![cfg(not(tarpaulin_include))]

use astroport_test::coins::TestCoin;
use astroport_test::cw_multi_test::AppResponse;
use cosmwasm_std::{Addr, Decimal, Decimal256, Uint128};
use std::str::FromStr;

use astroport_pair_lsd::error::ContractError;
use astroport_pair_lsd::msg::{LsdPoolUpdateParams, RateProviderParams};

use crate::helper::{
    AppExtension, Helper, HubQuery, RateSource, Setup, ERIS_ARB_VAULT, ERIS_HUB, PRISM_HUB, STADER,
    STEAK_HUB,
};

mod helper;

const UNIT: u128 = 1_000_000;

fn luna() -> TestCoin {
    TestCoin::native("uluna")
}

fn amp() -> TestCoin {
    TestCoin::cw20("ampLUNA")
}

fn arb() -> TestCoin {
    TestCoin::cw20("arbLUNA")
}

fn owner() -> Addr {
    Addr::unchecked("owner")
}

fn luna_amp_setup(registered: bool) -> Setup {
    Setup {
        test_coins: vec![luna(), amp()],
        amp: 100,
        fee_bps: 5,
        rates: vec![RateSource::new(&amp(), ERIS_HUB, "2.5")],
        registered,
    }
}

fn luna_amp_pool(registered: bool) -> Helper {
    let mut helper = Helper::new(&owner(), luna_amp_setup(registered)).unwrap();
    let assets = [
        helper.asset(&luna(), 2_500_000 * UNIT),
        helper.asset(&amp(), 1_000_000 * UNIT),
    ];
    helper.provide_liquidity(&owner(), &assets, None).unwrap();
    helper
}

fn swap(helper: &mut Helper, user: &Addr, from: &TestCoin, to: &TestCoin, amount: u128) -> u128 {
    let offer = helper.asset(from, amount);
    helper.give_me_money(&[offer.clone()], user);
    let before = helper.coin_balance(to, user);
    helper.swap(user, &offer, None).unwrap();
    helper.coin_balance(to, user) - before
}

fn swap_err(helper: &mut Helper, from: &TestCoin, amount: u128) -> ContractError {
    let user = Addr::unchecked("failing_user");
    let offer = helper.asset(from, amount);
    helper.give_me_money(&[offer.clone()], &user);
    helper
        .swap(&user, &offer, None)
        .unwrap_err()
        .downcast()
        .unwrap()
}

fn wasm_attr(resp: &AppResponse, key: &str) -> String {
    resp.events
        .iter()
        .filter(|event| event.ty == "wasm")
        .flat_map(|event| event.attributes.iter())
        .find(|attr| attr.key == key)
        .unwrap()
        .value
        .clone()
}

fn assert_within(value: u128, low: u128, high: u128) {
    assert!(
        value >= low && value <= high,
        "{value} is not within {low}..={high}"
    );
}

#[test]
fn swaps_at_the_redemption_rate() {
    let mut helper = luna_amp_pool(false);
    let user = Addr::unchecked("user");

    assert_eq!(
        helper.native_balance(&helper.lp_token, &owner()),
        5_000_000 * UNIT - 1000
    );

    let offer = helper.asset(&luna(), 1000 * UNIT);
    let sim = helper.simulate_swap(&offer, None).unwrap();
    assert!(sim.spread_amount.u128() < 10_000);

    let received = swap(&mut helper, &user, &luna(), &amp(), 1000 * UNIT);
    assert_eq!(received, sim.return_amount.u128());
    assert_within(received, 399_790_000, 399_800_000);

    let ask = helper.asset(&amp(), 400 * UNIT);
    let reverse = helper.simulate_reverse_swap(&ask, None).unwrap();
    assert_within(reverse.offer_amount.u128(), 1_000_400_000, 1_000_600_000);

    let offer = helper.asset(&amp(), 400 * UNIT);
    let sim = helper.simulate_swap(&offer, None).unwrap();
    let received = swap(&mut helper, &user, &amp(), &luna(), 400 * UNIT);
    assert_eq!(received, sim.return_amount.u128());
    assert_within(received, 999_400_000, 999_600_000);
}

#[test]
fn two_rate_providers() {
    let mut helper = Helper::new(
        &owner(),
        Setup {
            test_coins: vec![amp(), arb()],
            amp: 100,
            fee_bps: 5,
            rates: vec![
                RateSource::new(&amp(), ERIS_HUB, "2.5"),
                RateSource::new(&arb(), ERIS_ARB_VAULT, "3.2"),
            ],
            registered: false,
        },
    )
    .unwrap();
    let assets = [
        helper.asset(&amp(), 320_000 * UNIT),
        helper.asset(&arb(), 250_000 * UNIT),
    ];
    helper.provide_liquidity(&owner(), &assets, None).unwrap();
    assert_eq!(helper.query_d().unwrap().u128(), 1_600_000 * UNIT);

    let user = Addr::unchecked("user");
    let received = swap(&mut helper, &user, &amp(), &arb(), 1000 * UNIT);
    assert_within(received, 780_800_000, 780_860_000);

    let received = swap(&mut helper, &user, &arb(), &amp(), 1000 * UNIT);
    assert_within(received, 1_279_300_000, 1_279_400_000);
}

#[test]
fn reads_every_hub_response_shape() {
    for template in [ERIS_HUB, ERIS_ARB_VAULT, STADER, PRISM_HUB, STEAK_HUB] {
        let lsd = TestCoin::cw20("LSD");
        let mut helper = Helper::new(
            &owner(),
            Setup {
                test_coins: vec![luna(), lsd.clone()],
                amp: 100,
                fee_bps: 5,
                rates: vec![RateSource::new(&lsd, template, "2.0000000000000004")],
                registered: false,
            },
        )
        .unwrap();
        let assets = [
            helper.asset(&luna(), 2_000_000 * UNIT),
            helper.asset(&lsd, 1_000_000 * UNIT),
        ];
        helper.provide_liquidity(&owner(), &assets, None).unwrap();

        let received = swap(
            &mut helper,
            &Addr::unchecked("user"),
            &luna(),
            &lsd,
            1000 * UNIT,
        );
        assert_within(received, 499_740_000, 499_750_000);
    }
}

#[test]
fn rate_increase_reprices_the_pool() {
    let mut helper = luna_amp_pool(false);
    let user = Addr::unchecked("user");
    assert_eq!(helper.query_d().unwrap().u128(), 5_000_000 * UNIT);

    helper.set_rate(&amp(), ERIS_HUB, "2.51");

    assert_within(
        helper.query_d().unwrap().u128(),
        5_009_990 * UNIT,
        5_010_000 * UNIT,
    );
    let received = swap(&mut helper, &user, &luna(), &amp(), 1000 * UNIT);
    assert_within(received, 398_200_000, 398_230_000);

    let received = swap(&mut helper, &user, &amp(), &luna(), 100 * UNIT);
    assert_within(received, 250_850_000, 250_880_000);
}

#[test]
fn rate_guard() {
    let mut helper = luna_amp_pool(false);
    let user = Addr::unchecked("user");

    helper.set_rate(&amp(), ERIS_HUB, "2.55");

    assert!(matches!(
        swap_err(&mut helper, &luna(), UNIT),
        ContractError::RateOutOfBounds { .. }
    ));
    let offer = helper.asset(&luna(), UNIT);
    assert!(helper.simulate_swap(&offer, None).is_err());
    let assets = [helper.asset(&luna(), UNIT), helper.asset(&amp(), UNIT)];
    assert!(matches!(
        helper
            .provide_liquidity(&owner(), &assets, None)
            .unwrap_err()
            .downcast()
            .unwrap(),
        ContractError::RateOutOfBounds { .. }
    ));

    let luna_before = helper.coin_balance(&luna(), &owner());
    helper
        .withdraw_liquidity(&owner(), 5 * UNIT, vec![], None)
        .unwrap();
    assert_eq!(
        helper.coin_balance(&luna(), &owner()) - luna_before,
        2_500_000
    );

    helper.app.next_block(3 * 86400);
    assert!(matches!(
        swap_err(&mut helper, &luna(), UNIT),
        ContractError::RateOutOfBounds { .. }
    ));

    helper.app.next_block(2 * 86400);
    swap(&mut helper, &user, &luna(), &amp(), UNIT);
    let provider = helper.query_config().rate_providers.remove(0);
    assert_eq!(
        provider.checkpoint_rate,
        Decimal256::from_str("2.55").unwrap()
    );
    assert_eq!(provider.rate, Some(Decimal256::from_str("2.55").unwrap()));

    helper.set_rate(&amp(), ERIS_HUB, "2.5");
    assert!(matches!(
        swap_err(&mut helper, &luna(), UNIT),
        ContractError::RateOutOfBounds { .. }
    ));

    let accept = LsdPoolUpdateParams::SetRateProvider(RateProviderParams {
        asset_info: provider.asset_info.clone(),
        contract: provider.contract.to_string(),
        query: provider.query.clone(),
        max_daily_increase: provider.max_daily_increase,
        max_daily_decrease: provider.max_daily_decrease,
    });
    assert_eq!(
        helper
            .update_config(&user, &accept)
            .unwrap_err()
            .downcast::<ContractError>()
            .unwrap(),
        ContractError::Unauthorized {}
    );
    helper.update_config(&owner(), &accept).unwrap();
    swap(&mut helper, &user, &luna(), &amp(), UNIT);
    assert_eq!(
        helper.query_config().rate_providers[0].checkpoint_rate,
        Decimal256::from_str("2.5").unwrap()
    );

    helper.set_rate(&amp(), ERIS_HUB, "0");
    assert!(matches!(
        swap_err(&mut helper, &luna(), UNIT),
        ContractError::Std(_)
    ));
    assert_eq!(helper.query_config().rate_providers[0].rate, None);
}

#[test]
fn steps_within_the_daily_limit_pass_on_a_busy_pool() {
    let mut helper = luna_amp_pool(false);
    let user = Addr::unchecked("user");

    for rate in ["2.501", "2.502", "2.503", "2.504", "2.505", "2.506"] {
        helper.app.next_block(6);
        swap(&mut helper, &user, &luna(), &amp(), UNIT);
        helper.set_rate(&amp(), ERIS_HUB, rate);
        swap(&mut helper, &user, &luna(), &amp(), UNIT);
    }

    helper.set_rate(&amp(), ERIS_HUB, "2.513");
    assert!(matches!(
        swap_err(&mut helper, &luna(), UNIT),
        ContractError::RateOutOfBounds { .. }
    ));
}

#[test]
fn maker_fee_starts_once_the_pair_type_is_registered() {
    let user = Addr::unchecked("user");

    let mut helper = luna_amp_pool(false);
    let offer = helper.asset(&luna(), 1000 * UNIT);
    helper.give_me_money(&[offer.clone()], &user);
    let resp = helper.swap(&user, &offer, None).unwrap();
    assert_within(
        wasm_attr(&resp, "commission_amount").parse().unwrap(),
        199_990,
        200_000,
    );
    assert_eq!(wasm_attr(&resp, "maker_fee_amount"), "0");
    let maker = helper.maker.clone();
    assert_eq!(helper.coin_balance(&amp(), &maker), 0);

    let mut helper = luna_amp_pool(true);
    let offer = helper.asset(&luna(), 1000 * UNIT);
    helper.give_me_money(&[offer.clone()], &user);
    let resp = helper.swap(&user, &offer, None).unwrap();
    let commission: u128 = wasm_attr(&resp, "commission_amount").parse().unwrap();
    assert_within(commission, 199_990, 200_000);
    let maker = helper.maker.clone();
    assert_eq!(helper.coin_balance(&amp(), &maker), commission / 2);

    helper
        .update_config(&owner(), &LsdPoolUpdateParams::UpdateFee { fee_bps: 30 })
        .unwrap();
    assert_eq!(helper.query_config().fee_bps, 30);
    helper.give_me_money(&[offer.clone()], &user);
    let resp = helper.swap(&user, &offer, None).unwrap();
    assert_within(
        wasm_attr(&resp, "commission_amount").parse().unwrap(),
        1_199_000,
        1_200_000,
    );

    assert_eq!(
        helper
            .update_config(&owner(), &LsdPoolUpdateParams::UpdateFee { fee_bps: 101 })
            .unwrap_err()
            .downcast::<ContractError>()
            .unwrap(),
        ContractError::FeeOutOfBounds {}
    );
}

#[test]
fn validates_parameters() {
    let err = |setup: Setup| -> ContractError {
        Helper::new(&owner(), setup)
            .unwrap_err()
            .downcast()
            .unwrap()
    };

    let mut setup = luna_amp_setup(false);
    setup.rates = vec![];
    assert_eq!(err(setup), ContractError::RateProviderMissing {});

    let mut setup = luna_amp_setup(false);
    setup.rates[0].max_daily_increase = Decimal::percent(11);
    assert_eq!(err(setup), ContractError::RateLimitOutOfBounds {});

    let mut setup = luna_amp_setup(false);
    setup.rates.push(RateSource::new(&amp(), ERIS_HUB, "2.5"));
    assert_eq!(err(setup), ContractError::DoublingAssets {});

    let mut setup = luna_amp_setup(false);
    setup.fee_bps = 101;
    assert_eq!(err(setup), ContractError::FeeOutOfBounds {});

    let mut helper = luna_amp_pool(false);
    let hub = helper.hubs[&amp()].to_string();
    let foreign = LsdPoolUpdateParams::SetRateProvider(RateProviderParams {
        asset_info: astroport::asset::native_asset_info("stluna".to_string()),
        contract: hub,
        query: cosmwasm_std::to_json_binary(&HubQuery::State {}).unwrap(),
        max_daily_increase: Decimal::permille(5),
        max_daily_decrease: Decimal::permille(5),
    });
    assert!(matches!(
        helper
            .update_config(&owner(), &foreign)
            .unwrap_err()
            .downcast()
            .unwrap(),
        ContractError::InvalidAsset(_)
    ));
}

#[test]
fn provide_and_withdraw() {
    let mut helper = luna_amp_pool(false);
    let user = Addr::unchecked("user");

    let assets = [
        helper.asset(&luna(), 250 * UNIT),
        helper.asset(&amp(), 100 * UNIT),
    ];
    helper.give_me_money(&assets, &user);
    let expected = helper.simulate_provide(&assets).unwrap();
    helper.provide_liquidity(&user, &assets, None).unwrap();
    let shares = helper.native_balance(&helper.lp_token, &user);
    assert_eq!(shares, expected.u128());
    assert_within(shares, 500 * UNIT - 10, 500 * UNIT);

    helper
        .withdraw_liquidity(&user, shares, vec![], None)
        .unwrap();
    assert_within(
        helper.coin_balance(&luna(), &user),
        250 * UNIT - 10,
        250 * UNIT,
    );
    assert_within(
        helper.coin_balance(&amp(), &user),
        100 * UNIT - 10,
        100 * UNIT,
    );

    let one_sided = [helper.asset(&luna(), 0), helper.asset(&amp(), 400 * UNIT)];
    helper.give_me_money(&one_sided, &user);
    helper.provide_liquidity(&user, &one_sided, None).unwrap();
    let shares = helper.native_balance(&helper.lp_token, &user);
    assert_within(shares, 999_900_000, 1000 * UNIT);
}

#[test]
fn cumulative_prices_are_in_token_terms() {
    let mut helper = luna_amp_pool(false);
    helper.app.next_block(100);

    let prices = helper.query_prices().unwrap().cumulative_prices;
    let price = |from: &TestCoin, to: &TestCoin| -> Uint128 {
        prices
            .iter()
            .find(|(a, b, _)| a == &helper.assets[from] && b == &helper.assets[to])
            .unwrap()
            .2
    };

    assert_within(price(&amp(), &luna()).u128(), 249_990_000, 250_000_000);
    assert_within(price(&luna(), &amp()).u128(), 39_999_000, 40_000_000);
}

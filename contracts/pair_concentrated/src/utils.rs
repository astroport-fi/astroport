use cosmwasm_std::{
    to_json_binary, wasm_execute, Addr, Api, CosmosMsg, Decimal, Decimal256, Env, Fraction,
    QuerierWrapper, StdError, StdResult, Uint128,
};
use cw20::Cw20ExecuteMsg;
use itertools::Itertools;

use astroport::asset::{Asset, AssetInfo, Decimal256Ext, DecimalAsset};
use astroport::cosmwasm_ext::AbsDiff;
use astroport::querier::{query_factory_config, query_supply};
use astroport_factory::state::pair_key;

use crate::consts::{
    DEFAULT_SLIPPAGE, MAX_ALLOWED_SLIPPAGE, N, OFFER_PERCENT, TWAP_PRECISION_DEC, TWO,
};
use crate::error::ContractError;
use crate::math::{calc_d, calc_y, get_xcp};
use crate::state::{Config, PoolParams, Precisions, PriceState};

/// Helper function to check the given asset infos are valid.
pub(crate) fn check_asset_infos(
    api: &dyn Api,
    asset_infos: &[AssetInfo],
) -> Result<(), ContractError> {
    if !asset_infos.iter().all_unique() {
        return Err(ContractError::DoublingAssets {});
    }

    asset_infos
        .iter()
        .try_for_each(|asset_info| asset_info.check(api))
        .map_err(Into::into)
}

/// Helper function to check that the assets in a given array are valid.
pub(crate) fn check_assets(api: &dyn Api, assets: &[Asset]) -> Result<(), ContractError> {
    let asset_infos = assets.iter().map(|asset| asset.info.clone()).collect_vec();
    check_asset_infos(api, &asset_infos)
}

/// Checks that cw20 token is part of the pool.
///
/// * **cw20_sender** is cw20 token address which is being checked.
pub(crate) fn check_cw20_in_pool(config: &Config, cw20_sender: &Addr) -> Result<(), ContractError> {
    for asset_info in &config.pair_info.asset_infos {
        match asset_info {
            AssetInfo::Token { contract_addr } if contract_addr == cw20_sender => return Ok(()),
            _ => {}
        }
    }

    Err(ContractError::Unauthorized {})
}

/// Mint LP tokens for a beneficiary and auto stake the tokens in the Generator contract (if auto staking is specified).
///
/// * **recipient** LP token recipient.
///
/// * **amount** amount of LP tokens that will be minted for the recipient.
///
/// * **auto_stake** determines whether the newly minted LP tokens will
/// be automatically staked in the Generator on behalf of the recipient.
pub(crate) fn mint_liquidity_token_message(
    querier: QuerierWrapper,
    config: &Config,
    contract_address: &Addr,
    recipient: &Addr,
    amount: Uint128,
    auto_stake: bool,
) -> Result<Vec<CosmosMsg>, ContractError> {
    let lp_token = &config.pair_info.liquidity_token;

    // If no auto-stake - just mint to recipient
    if !auto_stake {
        return Ok(vec![wasm_execute(
            lp_token,
            &Cw20ExecuteMsg::Mint {
                recipient: recipient.to_string(),
                amount,
            },
            vec![],
        )?
        .into()]);
    }

    // Mint for the pair contract and stake into the Generator contract
    let generator = query_factory_config(&querier, &config.factory_addr)?.generator_address;

    if let Some(generator) = generator {
        Ok(vec![
            wasm_execute(
                lp_token,
                &Cw20ExecuteMsg::Mint {
                    recipient: contract_address.to_string(),
                    amount,
                },
                vec![],
            )?
            .into(),
            wasm_execute(
                lp_token,
                &Cw20ExecuteMsg::Send {
                    contract: generator.to_string(),
                    amount,
                    msg: to_json_binary(&astroport::generator::Cw20HookMsg::DepositFor(
                        recipient.to_string(),
                    ))?,
                },
                vec![],
            )?
            .into(),
        ])
    } else {
        Err(ContractError::AutoStakeError {})
    }
}

/// Return the amount of tokens that a specific amount of LP tokens would withdraw.
///
/// * **pools** assets available in the pool.
///
/// * **amount** amount of LP tokens to calculate underlying amounts for.
///
/// * **total_share** total amount of LP tokens currently issued by the pool.
pub(crate) fn get_share_in_assets(
    pools: &[DecimalAsset],
    amount: Uint128,
    total_share: Uint128,
) -> Vec<DecimalAsset> {
    let share_ratio = if !total_share.is_zero() {
        Decimal256::from_ratio(amount, total_share)
    } else {
        Decimal256::zero()
    };

    pools
        .iter()
        .map(|pool| DecimalAsset {
            info: pool.info.clone(),
            amount: pool.amount * share_ratio,
        })
        .collect()
}

/// If `belief_price` and `max_spread` are both specified, we compute a new spread,
/// otherwise we just use the swap spread to check `max_spread`.
///
/// * **belief_price** belief price used in the swap.
///
/// * **max_spread** max spread allowed so that the swap can be executed successfuly.
///
/// * **offer_amount** amount of assets to swap.
///
/// * **return_amount** amount of assets  a user wants to receive from the swap.
///
/// * **spread_amount** spread used in the swap.
pub(crate) fn assert_max_spread(
    belief_price: Option<Decimal>,
    max_spread: Option<Decimal>,
    offer_amount: Uint128,
    return_amount: Uint128,
    spread_amount: Uint128,
) -> Result<(), ContractError> {
    let max_spread = max_spread.map(Decimal256::from).unwrap_or(DEFAULT_SLIPPAGE);
    if max_spread > MAX_ALLOWED_SLIPPAGE {
        return Err(ContractError::AllowedSpreadAssertion {});
    }

    if let Some(belief_price) = belief_price {
        let expected_return = offer_amount
            * belief_price.inv().ok_or_else(|| {
                ContractError::Std(StdError::generic_err(
                    "Invalid belief_price. Check the input values.",
                ))
            })?;

        let spread_amount = expected_return.saturating_sub(return_amount);

        if return_amount < expected_return
            && Decimal256::from_ratio(spread_amount, expected_return) > max_spread
        {
            return Err(ContractError::MaxSpreadAssertion {});
        }
    } else if Decimal256::from_ratio(spread_amount, return_amount + spread_amount) > max_spread {
        return Err(ContractError::MaxSpreadAssertion {});
    }

    Ok(())
}

/// Returns the total amount of assets in the pool as well as the total amount of LP tokens currently minted.
pub(crate) fn pool_info(
    querier: QuerierWrapper,
    config: &Config,
) -> StdResult<(Vec<Asset>, Uint128)> {
    let pools = config
        .pair_info
        .query_pools(&querier, &config.pair_info.contract_addr)?;
    let total_share = query_supply(&querier, &config.pair_info.liquidity_token)?;

    Ok((pools, total_share))
}

/// Returns current pool's volumes where amount is in [`Decimal256`] form.
pub(crate) fn query_pools(
    querier: QuerierWrapper,
    addr: &Addr,
    config: &Config,
    precisions: &Precisions,
) -> Result<Vec<DecimalAsset>, ContractError> {
    config
        .pair_info
        .query_pools(&querier, addr)?
        .into_iter()
        .map(|asset| {
            asset
                .to_decimal_asset(precisions.get_precision(&asset.info)?)
                .map_err(Into::into)
        })
        .collect()
}

/// Checks whether it possible to make a swap or not.
pub(crate) fn before_swap_check(pools: &[DecimalAsset], offer_amount: Decimal256) -> StdResult<()> {
    if offer_amount.is_zero() {
        return Err(StdError::generic_err("Swap amount must not be zero"));
    }
    if pools.iter().any(|a| a.amount.is_zero()) {
        return Err(StdError::generic_err("One of the pools is empty"));
    }

    Ok(())
}

/// This structure is for internal use only. Represents swap's result.
pub struct SwapResult {
    pub dy: Decimal256,
    pub spread_fee: Decimal256,
    pub maker_fee: Decimal256,
    pub total_fee: Decimal256,
}

impl SwapResult {
    /// Calculates and returns **last price** where:
    /// - last_price is a price for repeg algo
    pub fn calc_last_prices(&self, offer_amount: Decimal256, offer_ind: usize) -> Decimal256 {
        if offer_ind == 0 {
            offer_amount / (self.dy + self.maker_fee)
        } else {
            (self.dy + self.maker_fee) / offer_amount
        }
    }
}

/// Performs swap simulation to calculate price.
pub fn calc_last_prices(xs: &[Decimal256], config: &Config, env: &Env) -> StdResult<Decimal256> {
    let mut offer_amount = Decimal256::one().min(xs[0] * OFFER_PERCENT);
    if offer_amount.is_zero() {
        offer_amount = Decimal256::raw(1u128);
    }

    let last_price = compute_swap(xs, offer_amount, 1, config, env, Decimal256::zero())?
        .calc_last_prices(offer_amount, 0);

    Ok(last_price)
}

/// The pool's marginal price of asset 1 in asset 0, before fees. Like Curve's get_p(), this is
/// what the oracle should see after a trade or a deposit. A fee-inclusive quote would sit one fee
/// above the mid on every update and drift the oracle upwards.
pub fn calc_spot_price(xs: &[Decimal256], config: &Config, env: &Env) -> StdResult<Decimal256> {
    let mut offer_amount = Decimal256::one().min(xs[0] * OFFER_PERCENT);
    if offer_amount.is_zero() {
        offer_amount = Decimal256::raw(1u128);
    }

    let price_scale = config.pool_state.price_state.price_scale;
    let mut ixs = vec![xs[0], xs[1] * price_scale];
    let amp_gamma = config.pool_state.get_amp_gamma(env);
    let d = calc_d(&ixs, &amp_gamma)?;
    ixs[0] += offer_amount;
    let new_y = calc_y(&ixs, d, &amp_gamma, 1)?;
    let dy = ixs[1].checked_sub(new_y)? / price_scale;

    offer_amount
        .checked_div(dy)
        .map_err(|e| StdError::generic_err(e.to_string()))
}

/// Calculate swap result.
pub fn compute_swap(
    xs: &[Decimal256],
    offer_amount: Decimal256,
    ask_ind: usize,
    config: &Config,
    env: &Env,
    maker_fee_share: Decimal256,
) -> StdResult<SwapResult> {
    let offer_ind = 1 ^ ask_ind;

    let mut ixs = xs.to_vec();
    ixs[1] *= config.pool_state.price_state.price_scale;

    let amp_gamma = config.pool_state.get_amp_gamma(env);
    let d = calc_d(&ixs, &amp_gamma)?;

    if offer_ind == 1 {
        ixs[offer_ind] += offer_amount * config.pool_state.price_state.price_scale;
    } else {
        ixs[offer_ind] += offer_amount;
    }

    let new_y = calc_y(&ixs, d, &amp_gamma, ask_ind)?;
    let mut dy = ixs[ask_ind] - new_y;
    ixs[ask_ind] = new_y;

    // Derive spread using oracle price
    let spread_fee = if ask_ind == 1 {
        dy /= config.pool_state.price_state.price_scale;
        (offer_amount / config.pool_state.price_state.oracle_price).saturating_sub(dy)
    } else {
        offer_amount.saturating_sub(dy / config.pool_state.price_state.oracle_price)
    };

    let fee_rate = config.pool_params.fee(&ixs);
    let total_fee = fee_rate * dy;
    dy -= total_fee;

    Ok(SwapResult {
        dy,
        spread_fee,
        maker_fee: total_fee * maker_fee_share,
        total_fee,
    })
}

/// Returns an amount of offer assets for a specified amount of ask assets.
pub fn compute_offer_amount(
    xs: &[Decimal256],
    mut want_amount: Decimal256,
    ask_ind: usize,
    config: &Config,
    env: &Env,
) -> StdResult<(Decimal256, Decimal256, Decimal256)> {
    let offer_ind = 1 ^ ask_ind;

    if ask_ind == 1 {
        want_amount *= config.pool_state.price_state.price_scale
    }

    let mut ixs = xs.to_vec();
    ixs[1] *= config.pool_state.price_state.price_scale;

    let amp_gamma = config.pool_state.get_amp_gamma(env);
    let d = calc_d(&ixs, &amp_gamma)?;

    // It's hard to predict fee rate thus we use maximum possible fee rate
    let before_fee = want_amount
        * (Decimal256::one() - Decimal256::from(config.pool_params.out_fee))
            .inv()
            .unwrap();
    let mut fee = before_fee - want_amount;

    ixs[ask_ind] -= before_fee;

    let new_y = calc_y(&ixs, d, &amp_gamma, offer_ind)?;
    let mut dy = new_y - ixs[offer_ind];

    let mut spread_fee = dy.saturating_sub(before_fee);
    if offer_ind == 1 {
        dy /= config.pool_state.price_state.price_scale;
        spread_fee /= config.pool_state.price_state.price_scale;
        fee /= config.pool_state.price_state.price_scale;
    }

    Ok((dy, spread_fee, fee))
}

/// Accumulate token prices for the assets in the pool.
pub fn accumulate_prices(env: &Env, config: &mut Config, last_real_price: Decimal256) {
    let block_time = env.block.time.seconds();
    if block_time <= config.block_time_last {
        return;
    }

    let time_elapsed = Uint128::from(block_time - config.block_time_last);

    for (from, _, value) in config.cumulative_prices.iter_mut() {
        let price = if &config.pair_info.asset_infos[0] == from {
            last_real_price.inv().unwrap()
        } else {
            last_real_price
        };
        // Price max value = 1e18 bc smallest value in Decimal is 1e-18.
        // Thus highest inverted price is 1/1e-18.
        // (price * twap) max value = 1e24 which fits into Uint128 thus we use unwrap here
        let price: Uint128 = (price * TWAP_PRECISION_DEC)
            .to_uint128_with_precision(0u8)
            .unwrap();
        // time_elapsed * price does not need checked_mul.
        // price max value = 1e24, u128 max value = 340282366920938463463374607431768211455
        // overflow is possible if time_elapsed > 340282366920939 seconds ~ 10790283 years
        *value = value.wrapping_add(time_elapsed * price);
    }

    config.block_time_last = block_time;
}

/// Calculate provide fee applied on the amount of LP tokens. Only charged for imbalanced provide.
/// * `deposits` - internal repr of deposit
/// * `xp` - internal repr of pools
pub fn calc_provide_fee(
    deposits: &[Decimal256],
    xp: &[Decimal256],
    params: &PoolParams,
) -> Decimal256 {
    let sum = deposits[0] + deposits[1];
    let avg = sum / N;

    deposits[0].diff(avg) * params.fee(xp) / sum
}

/// This is an internal function that enforces slippage tolerance for provides. Returns actual slippage.
pub fn assert_slippage_tolerance(
    deposits: &[Decimal256],
    actual_share: Decimal256,
    price_state: &PriceState,
    slippage_tolerance: Option<Decimal>,
) -> Result<Decimal256, ContractError> {
    let slippage_tolerance = slippage_tolerance
        .map(Into::into)
        .unwrap_or(DEFAULT_SLIPPAGE);
    if slippage_tolerance > MAX_ALLOWED_SLIPPAGE {
        return Err(ContractError::AllowedSpreadAssertion {});
    }

    let deposit_value = deposits[0] + deposits[1] * price_state.price_scale;
    let lp_expected = (deposit_value / TWO * deposit_value / (TWO * price_state.price_scale))
        .sqrt()
        / price_state.xcp_profit_real;
    let slippage = lp_expected.saturating_sub(actual_share) / lp_expected;

    if slippage > slippage_tolerance {
        return Err(ContractError::MaxSpreadAssertion {});
    }

    Ok(slippage)
}

// Checks whether the pair is registered in the factory or not.
pub fn check_pair_registered(
    querier: QuerierWrapper,
    factory: &Addr,
    asset_infos: &[AssetInfo],
) -> StdResult<bool> {
    astroport_factory::state::PAIRS
        .query(&querier, factory.clone(), &pair_key(asset_infos))
        .map(|inner| inner.is_some())
}

/// Resets the price state of a pool whose oracle and price scale were manipulated.
///
/// Spot price rises with price scale from around half the pool's balance ratio up to a peak,
/// then falls as the pool gets too lopsided. Along that rising side, price scale is set to the
/// value at which the spot price equals `market_price`, so the reset itself creates no
/// arbitrage. When the current balances can't reach the market price, price scale is set to the
/// peak, the closest the pool can get. Either way the reset fails unless the resulting spot price
/// is within `tolerance` of the market price.
///
/// The oracle and last price are set to `market_price`, and the profit figures are re-based on
/// the pool's current virtual price. The pool then repegs towards the market like a fresh pool,
/// paying for it out of the fees it earns from here on.
///
/// Returns the pool's spot price after the reset.
///
/// * **xs** - pool balances, not scaled by price scale
pub fn reset_price_state(
    config: &mut Config,
    env: &Env,
    xs: &[Decimal256],
    total_lp: Decimal256,
    market_price: Decimal256,
    tolerance: Decimal256,
) -> Result<Decimal256, ContractError> {
    if market_price.is_zero() || total_lp.is_zero() || xs.iter().any(|x| x.is_zero()) {
        return Err(StdError::generic_err("Can't reset the price state of an empty pool").into());
    }

    let mut probe = config.clone();
    let mut spot_at = |scale: Decimal256| -> StdResult<Decimal256> {
        probe.pool_state.price_state.price_scale = scale;
        calc_spot_price(xs, &probe, env)
    };

    // Walk up the rising side of the spot price curve in 2% steps, starting from half the
    // balance ratio, where the curve bottoms out
    let two = Decimal256::from_ratio(2u8, 1u8);
    let step = Decimal256::percent(102);
    let balance_ratio = xs[0] / xs[1];
    let ceiling = balance_ratio * Decimal256::from_ratio(16u8, 1u8);
    let mut prev_scale = balance_ratio / two;
    let mut prev_spot = spot_at(prev_scale)?;
    if prev_spot >= market_price {
        return Err(
            StdError::generic_err("Market price is below the pool's reachable range").into(),
        );
    }
    let mut before_prev_scale = prev_scale;
    let price_scale = loop {
        let scale = prev_scale * step;
        if scale <= prev_scale || scale > ceiling {
            return Err(StdError::generic_err("No price scale matches the market price").into());
        }
        let spot = spot_at(scale)?;

        if spot >= market_price {
            // Crossed the market price: bisect between the last two steps
            let (mut lo, mut hi) = (prev_scale, scale);
            for _ in 0..64 {
                let mid = (lo + hi) / two;
                if spot_at(mid)? >= market_price {
                    hi = mid;
                } else {
                    lo = mid;
                }
            }
            break hi;
        }

        if spot < prev_spot {
            // Passed the peak without reaching the market price: locate the peak
            let (mut lo, mut hi) = (before_prev_scale, scale);
            let three = Decimal256::from_ratio(3u8, 1u8);
            for _ in 0..64 {
                let third = (hi - lo) / three;
                let (m1, m2) = (lo + third, hi - third);
                if spot_at(m1)? < spot_at(m2)? {
                    lo = m1;
                } else {
                    hi = m2;
                }
            }
            break (lo + hi) / two;
        }

        before_prev_scale = prev_scale;
        prev_scale = scale;
        prev_spot = spot;
    };

    let spot = spot_at(price_scale)?;
    let deviation = spot.abs_diff(market_price) / market_price;
    if deviation > tolerance {
        return Err(StdError::generic_err(format!(
            "The pool's balances only reach a spot price of {spot}, \
             {deviation} away from the market price {market_price}"
        ))
        .into());
    }

    let amp_gamma = config.pool_state.get_amp_gamma(env);
    let d = calc_d(&[xs[0], xs[1] * price_scale], &amp_gamma)?;
    let virtual_price = get_xcp(d, price_scale) / total_lp;

    let price_state = &mut config.pool_state.price_state;
    price_state.price_scale = price_scale;
    price_state.oracle_price = market_price;
    price_state.last_price = market_price;
    price_state.last_price_update = env.block.time.seconds();
    price_state.xcp_profit = virtual_price;
    price_state.xcp_profit_real = virtual_price;
    price_state.xcp_profit_base = Some(virtual_price);

    Ok(spot)
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fmt::Display;
    use std::str::FromStr;

    use super::*;

    pub fn f64_to_dec<T>(val: f64) -> T
    where
        T: FromStr,
        T::Err: Error,
    {
        T::from_str(&val.to_string()).unwrap()
    }

    pub fn dec_to_f64(val: impl Display) -> f64 {
        f64::from_str(&val.to_string()).unwrap()
    }

    #[test]
    fn test_provide_fees() {
        let params = PoolParams {
            mid_fee: f64_to_dec(0.0026),
            out_fee: f64_to_dec(0.0045),
            fee_gamma: f64_to_dec(0.00023),
            ..PoolParams::default()
        };

        let fee_rate = calc_provide_fee(
            &[f64_to_dec(50_000f64), f64_to_dec(50_000f64)],
            &[f64_to_dec(100_000f64), f64_to_dec(100_000f64)],
            &params,
        );
        assert_eq!(dec_to_f64(fee_rate), 0.0);

        let fee_rate = calc_provide_fee(
            &[f64_to_dec(99_000f64), f64_to_dec(1_000f64)],
            &[f64_to_dec(100_000f64), f64_to_dec(100_000f64)],
            &params,
        );
        assert_eq!(dec_to_f64(fee_rate), 0.001274);

        let fee_rate = calc_provide_fee(
            &[f64_to_dec(99_000f64), f64_to_dec(1_000f64)],
            &[f64_to_dec(1_000f64), f64_to_dec(99_000f64)],
            &params,
        );
        assert_eq!(dec_to_f64(fee_rate), 0.002205);
    }
    struct DamagedPool {
        oracle_price: &'static str,
        last_price: &'static str,
        price_scale: &'static str,
        last_price_update: u64,
        xcp_profit: &'static str,
        xcp_profit_real: &'static str,
        future_time: u64,
        xs: [&'static str; 2],
        total_lp: &'static str,
    }

    /// LUNA/arbLUNA on Terra at height 24108660 (2026-12-08 18:24 UTC), after the incident
    const LUNA_ARBLUNA: DamagedPool = DamagedPool {
        oracle_price: "19.240375588168783059",
        last_price: "2.743734995166809004",
        price_scale: "640.269626863860195233",
        last_price_update: 1796752476,
        xcp_profit: "1.010049687640053959",
        xcp_profit_real: "1.146080128281279215",
        future_time: 1755772208,
        xs: ["81848.20715", "44339.836522"],
        total_lp: "90435.617878",
    };

    /// ampLUNA/arbLUNA on Terra at height 24108660 (2026-12-08 18:24 UTC), after the incident
    const AMPLUNA_ARBLUNA: DamagedPool = DamagedPool {
        oracle_price: "155.850217705051974569",
        last_price: "1.11607065218804451",
        price_scale: "298.486916097910145885",
        last_price_update: 1796749903,
        xcp_profit: "1.002494016827273544",
        xcp_profit_real: "1.532197474792121309",
        future_time: 1766416554,
        xs: ["169030.931935", "225565.609676"],
        total_lp: "222249.419281",
    };

    fn load(pool: &DamagedPool) -> (Config, Vec<Decimal256>, Decimal256, Env) {
        use crate::state::{AmpGamma, PoolState};
        use astroport::asset::{native_asset_info, token_asset_info, PairInfo};
        use astroport::factory::PairType;
        use cosmwasm_std::testing::mock_env;
        use cosmwasm_std::Timestamp;

        let dec = |val: &str| Decimal256::from_str(val).unwrap();
        let config = Config {
            pair_info: PairInfo {
                asset_infos: vec![
                    native_asset_info("uluna".to_string()),
                    token_asset_info(Addr::unchecked("arbluna")),
                ],
                contract_addr: Addr::unchecked("pair"),
                liquidity_token: Addr::unchecked("lp"),
                pair_type: PairType::Custom("concentrated".to_string()),
            },
            factory_addr: Addr::unchecked("factory"),
            block_time_last: 0,
            cumulative_prices: vec![],
            pool_params: PoolParams {
                mid_fee: f64_to_dec(0.0003),
                out_fee: f64_to_dec(0.0045),
                fee_gamma: f64_to_dec(0.3),
                repeg_profit_threshold: f64_to_dec(0.00000001),
                min_price_scale_delta: f64_to_dec(0.0000055),
                ma_half_time: 600,
                repeg_profit_floor: f64_to_dec(0.25),
            },
            pool_state: PoolState {
                initial: AmpGamma::default(),
                future: AmpGamma {
                    amp: f64_to_dec(500f64),
                    gamma: f64_to_dec(0.01),
                },
                future_time: pool.future_time,
                initial_time: 0,
                price_state: PriceState {
                    oracle_price: dec(pool.oracle_price),
                    last_price: dec(pool.last_price),
                    price_scale: dec(pool.price_scale),
                    last_price_update: pool.last_price_update,
                    xcp_profit: dec(pool.xcp_profit),
                    xcp_profit_real: dec(pool.xcp_profit_real),
                    xcp_profit_base: None,
                },
            },
            owner: None,
            track_asset_balances: false,
        };
        let mut env = mock_env();
        env.block.time = Timestamp::from_seconds(1796754250);

        (
            config,
            vec![dec(pool.xs[0]), dec(pool.xs[1])],
            dec(pool.total_lp),
            env,
        )
    }

    fn swap_and_update(
        config: &mut Config,
        xs: &mut [Decimal256],
        total_lp: Decimal256,
        env: &Env,
        offer_ind: usize,
        offer: Decimal256,
    ) -> Decimal256 {
        let ask_ind = 1 - offer_ind;
        let swap = compute_swap(xs, offer, ask_ind, config, env, f64_to_dec(0.333)).unwrap();
        xs[offer_ind] += offer;
        xs[ask_ind] -= swap.dy + swap.maker_fee;
        let last_price = calc_spot_price(xs, config, env).unwrap();
        let ixs = [xs[0], xs[1] * config.pool_state.price_state.price_scale];
        config
            .pool_state
            .update_price(&config.pool_params, env, total_lp, &ixs, last_price)
            .unwrap();
        swap.dy
    }

    /// Every 30 seconds: a value-neutral round trip of 0.5% of the LUNA side, and an arbitrage
    /// trade of 0.2% of the pool towards the market price whenever spot is off by more than 0.5%.
    fn trade(
        config: &mut Config,
        xs: &mut [Decimal256],
        total_lp: Decimal256,
        env: &mut Env,
        market_price: f64,
        rounds: usize,
    ) {
        for _ in 0..rounds {
            env.block.time = env.block.time.plus_seconds(30);
            let size = xs[0] * f64_to_dec::<Decimal256>(0.005);
            let got = swap_and_update(config, xs, total_lp, env, 0, size);
            swap_and_update(config, xs, total_lp, env, 1, got);

            let spot = dec_to_f64(calc_spot_price(xs, config, env).unwrap());
            if spot < market_price * 0.995 {
                let size = xs[0] * f64_to_dec::<Decimal256>(0.002);
                swap_and_update(config, xs, total_lp, env, 0, size);
            } else if spot > market_price * 1.005 {
                let size = xs[1] * f64_to_dec::<Decimal256>(0.002);
                swap_and_update(config, xs, total_lp, env, 1, size);
            }
        }
    }

    const TOLERANCE: Decimal256 = Decimal256::percent(5);

    /// About 12.5 hours of trading, 30 seconds apart
    const ROUNDS: usize = 1500;

    fn check_reset(pool: &DamagedPool, market_price: f64, reachable: bool) {
        let (mut config, mut xs, total_lp, mut env) = load(pool);
        let market: Decimal256 = f64_to_dec(market_price);

        let reported =
            reset_price_state(&mut config, &env, &xs, total_lp, market, TOLERANCE).unwrap();

        let ps = config.pool_state.price_state.clone();
        let spot = calc_spot_price(&xs, &config, &env).unwrap();
        assert_eq!(reported, spot);
        if reachable {
            assert!(
                (dec_to_f64(spot) / market_price - 1.0).abs() < 1e-6,
                "spot {spot} after the reset, market {market_price}"
            );
        } else {
            // The peak of the spot price curve: a little short of the market price
            let spot_at = |scale: Decimal256| {
                let mut probe = config.clone();
                probe.pool_state.price_state.price_scale = scale;
                calc_spot_price(&xs, &probe, &env).unwrap()
            };
            let nudge = f64_to_dec::<Decimal256>(1.001);
            assert!(spot_at(ps.price_scale * nudge) <= spot);
            assert!(spot_at(ps.price_scale / nudge) <= spot);
            let short = 1.0 - dec_to_f64(spot) / market_price;
            assert!(
                short > 0.0 && short < 0.03,
                "spot {spot}, market {market_price}"
            );
        }
        assert_eq!(ps.oracle_price, market);
        assert_eq!(ps.last_price, market);
        assert_eq!(ps.last_price_update, env.block.time.seconds());
        assert_eq!(ps.xcp_profit, ps.xcp_profit_real);
        assert_eq!(ps.xcp_profit_base, Some(ps.xcp_profit_real));
        // The pool lost value, so its virtual price is below the baseline of 1. Without the
        // re-base, the repeg gate would stay shut.
        assert!(ps.xcp_profit_real < Decimal256::one());

        // Control: the same trades without the re-base never move price scale
        let mut frozen = config.clone();
        frozen.pool_state.price_state.xcp_profit_base = None;
        let (mut frozen_xs, mut frozen_env) = (xs.clone(), env.clone());
        trade(
            &mut frozen,
            &mut frozen_xs,
            total_lp,
            &mut frozen_env,
            market_price,
            ROUNDS,
        );
        assert_eq!(frozen.pool_state.price_state.price_scale, ps.price_scale);

        // With the re-base the pool keeps trading, earns fees and repegs towards the market
        trade(
            &mut config,
            &mut xs,
            total_lp,
            &mut env,
            market_price,
            ROUNDS,
        );
        let after = &config.pool_state.price_state;
        assert!(after.xcp_profit_real >= ps.xcp_profit_real);
        let gap = |scale: Decimal256| (dec_to_f64(scale) / market_price - 1.0).abs();
        assert!(
            gap(after.price_scale) < gap(ps.price_scale),
            "price scale {} did not move towards the market from {}",
            after.price_scale,
            ps.price_scale
        );
    }

    #[test]
    fn reset_luna_arbluna() {
        // Price before the incident (out of reach for the current balances), and the pool's
        // last trade price when the state was taken
        check_reset(&LUNA_ARBLUNA, 3.10, false);
        check_reset(&LUNA_ARBLUNA, 2.7437, true);
    }

    #[test]
    fn reset_ampluna_arbluna() {
        check_reset(&AMPLUNA_ARBLUNA, 1.27, false);
        check_reset(&AMPLUNA_ARBLUNA, 1.1161, true);
    }

    #[test]
    fn reset_rejects_an_empty_pool() {
        let (mut config, _, total_lp, env) = load(&LUNA_ARBLUNA);
        let xs = vec![Decimal256::zero(), Decimal256::zero()];
        reset_price_state(&mut config, &env, &xs, total_lp, f64_to_dec(3.1), TOLERANCE)
            .unwrap_err();
    }

    /// Across market prices from far below to far above the pool's balance ratio, the reset
    /// either fails or leaves the spot price within tolerance of the market. It never succeeds
    /// with a price scale that misprices the pool.
    #[test]
    fn reset_never_returns_a_mispriced_pool() {
        for pool in [&LUNA_ARBLUNA, &AMPLUNA_ARBLUNA] {
            let (config, xs, total_lp, env) = load(pool);
            let ratio = dec_to_f64(xs[0] / xs[1]);
            let mut reached = 0;
            for i in 1..=120 {
                let market_price = ratio * i as f64 * 0.05;
                let market: Decimal256 = f64_to_dec(market_price);
                let mut reset = config.clone();
                match reset_price_state(&mut reset, &env, &xs, total_lp, market, TOLERANCE) {
                    Ok(spot) => {
                        reached += 1;
                        let actual = calc_spot_price(&xs, &reset, &env).unwrap();
                        assert_eq!(spot, actual);
                        let deviation = (dec_to_f64(actual) / market_price - 1.0).abs();
                        assert!(
                            deviation <= dec_to_f64(TOLERANCE) + 1e-12,
                            "market {market_price}: spot {actual}"
                        );
                    }
                    Err(_) => {
                        // Only out of reach of the current balances
                        let near_ratio = (0.8..=1.5).contains(&(market_price / ratio));
                        assert!(
                            !near_ratio,
                            "market {market_price} near the balance ratio failed"
                        );
                    }
                }
            }
            assert!(reached > 0);
        }
    }

    /// Proposals send raw JSON: `{}` for a plain migration, and a reset without a tolerance.
    /// Both must parse, with the missing fields as None.
    #[test]
    fn migrate_msg_parses_with_fields_omitted() {
        use astroport::pair_concentrated::MigrateMsg;
        use cosmwasm_std::{from_json, Decimal};

        let plain: MigrateMsg = from_json(br#"{}"#).unwrap();
        assert_eq!(plain, MigrateMsg::default());

        let reset: MigrateMsg = from_json(br#"{"reset_price":"3.1"}"#).unwrap();
        assert_eq!(reset.reset_price, Some(Decimal::from_str("3.1").unwrap()));
        assert_eq!(reset.reset_tolerance, None);

        from_json::<MigrateMsg>(br#"{"reset_prise":"3.1"}"#).unwrap_err();
    }

    /// An exact tolerance turns the peak fallback into an error rather than a near miss.
    #[test]
    fn reset_with_zero_tolerance_rejects_an_unreachable_market() {
        let (mut config, xs, total_lp, env) = load(&LUNA_ARBLUNA);
        let ratio = dec_to_f64(xs[0] / xs[1]);
        let tight = Decimal256::from_str("0.000001").unwrap();
        reset_price_state(
            &mut config,
            &env,
            &xs,
            total_lp,
            f64_to_dec(ratio * 3.0),
            tight,
        )
        .unwrap_err();
        reset_price_state(&mut config, &env, &xs, total_lp, f64_to_dec(ratio), tight).unwrap();
    }
}

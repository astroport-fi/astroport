use cosmwasm_schema::serde::Deserialize;
use cosmwasm_std::{
    Decimal, Decimal256, Deps, DepsMut, Env, QuerierWrapper, StdError, StdResult, Uint128, Uint256,
    WasmQuery,
};
use itertools::Itertools;

use astroport::asset::{AssetInfo, DecimalAsset};

use crate::error::ContractError;
use crate::msg::RateProviderParams;
use crate::state::{Config, RateProvider, RATE_PROVIDERS};

pub const RATE_WINDOW: u64 = 86400;
pub const MAX_DAILY_RATE_CHANGE: Decimal = Decimal::percent(10);

#[derive(Deserialize)]
#[serde(crate = "cosmwasm_schema::serde")]
struct ExchangeRate {
    exchange_rate: Decimal256,
}

#[derive(Deserialize)]
#[serde(crate = "cosmwasm_schema::serde")]
struct RateResponse {
    exchange_rate: Option<Decimal256>,
    state: Option<ExchangeRate>,
}

pub struct Rates(Vec<(AssetInfo, Decimal256)>);

impl Rates {
    pub fn of(&self, info: &AssetInfo) -> Decimal256 {
        self.0
            .iter()
            .find(|(asset_info, _)| asset_info == info)
            .map(|(_, rate)| *rate)
            .unwrap_or(Decimal256::one())
    }

    pub fn scale_amount(&self, info: &AssetInfo, amount: Decimal256) -> StdResult<Decimal256> {
        Ok(amount.checked_mul(self.of(info))?)
    }

    pub fn scale(&self, asset: &DecimalAsset) -> StdResult<DecimalAsset> {
        Ok(DecimalAsset {
            info: asset.info.clone(),
            amount: self.scale_amount(&asset.info, asset.amount)?,
        })
    }

    pub fn unscale(&self, info: &AssetInfo, amount: Uint128) -> StdResult<Uint128> {
        let rate = self.of(info);
        let unscaled = Uint256::from(amount)
            .checked_multiply_ratio(Decimal256::one().atomics(), rate.atomics())
            .map_err(|err| StdError::generic_err(err.to_string()))?;
        Ok(unscaled.try_into()?)
    }
}

pub fn query_rate(querier: &QuerierWrapper, provider: &RateProvider) -> StdResult<Decimal256> {
    let resp: RateResponse = querier.query(
        &WasmQuery::Smart {
            contract_addr: provider.contract.to_string(),
            msg: provider.query.clone(),
        }
        .into(),
    )?;

    resp.exchange_rate
        .or(resp.state.map(|state| state.exchange_rate))
        .filter(|rate| !rate.is_zero())
        .ok_or_else(|| StdError::generic_err("Rate provider returned no exchange_rate"))
}

fn checked_rate(
    querier: &QuerierWrapper,
    env: &Env,
    info: &AssetInfo,
    provider: &RateProvider,
) -> Result<Decimal256, ContractError> {
    let rate = query_rate(querier, provider)?;

    // The allowance is the daily limit times the days since the checkpoint, and never less
    // than one day's worth, so a step right after a checkpoint is not rejected.
    let elapsed = env
        .block
        .time
        .seconds()
        .saturating_sub(provider.checkpoint_time);
    let days = Decimal256::from_ratio(elapsed.max(RATE_WINDOW), RATE_WINDOW);
    let up = Decimal256::from(provider.max_daily_increase) * days;
    let down = (Decimal256::from(provider.max_daily_decrease) * days).min(Decimal256::one());
    let upper = provider.checkpoint_rate * (Decimal256::one() + up);
    let lower = provider.checkpoint_rate * (Decimal256::one() - down);

    if rate < lower || rate > upper {
        return Err(ContractError::RateOutOfBounds {
            asset: info.to_string(),
            rate,
            lower,
            upper,
        });
    }

    Ok(rate)
}

pub fn load_rates(deps: Deps, env: &Env, config: &Config) -> Result<Rates, ContractError> {
    config
        .pair_info
        .asset_infos
        .iter()
        .map(|info| {
            let rate = match RATE_PROVIDERS.may_load(deps.storage, info.to_string())? {
                Some(provider) => checked_rate(&deps.querier, env, info, &provider)?,
                None => Decimal256::one(),
            };
            Ok((info.clone(), rate))
        })
        .collect::<Result<Vec<_>, ContractError>>()
        .map(Rates)
}

pub fn update_rates(deps: DepsMut, env: &Env, config: &Config) -> Result<Rates, ContractError> {
    let rates = load_rates(deps.as_ref(), env, config)?;
    let now = env.block.time.seconds();

    for (info, rate) in &rates.0 {
        if let Some(mut provider) = RATE_PROVIDERS.may_load(deps.storage, info.to_string())? {
            if now >= provider.checkpoint_time + RATE_WINDOW {
                provider.checkpoint_rate = *rate;
                provider.checkpoint_time = now;
                RATE_PROVIDERS.save(deps.storage, info.to_string(), &provider)?;
            }
        }
    }

    Ok(rates)
}

pub fn set_rate_provider(
    deps: DepsMut,
    env: &Env,
    asset_infos: &[AssetInfo],
    params: RateProviderParams,
) -> Result<Decimal256, ContractError> {
    if !asset_infos.contains(&params.asset_info) {
        return Err(ContractError::InvalidAsset(params.asset_info.to_string()));
    }
    if params.max_daily_increase > MAX_DAILY_RATE_CHANGE
        || params.max_daily_decrease > MAX_DAILY_RATE_CHANGE
    {
        return Err(ContractError::RateLimitOutOfBounds {});
    }

    let mut provider = RateProvider {
        contract: deps.api.addr_validate(&params.contract)?,
        query: params.query,
        max_daily_increase: params.max_daily_increase,
        max_daily_decrease: params.max_daily_decrease,
        checkpoint_rate: Decimal256::one(),
        checkpoint_time: env.block.time.seconds(),
    };
    provider.checkpoint_rate = query_rate(&deps.querier, &provider)?;
    RATE_PROVIDERS.save(deps.storage, params.asset_info.to_string(), &provider)?;

    Ok(provider.checkpoint_rate)
}

pub fn check_rate_providers(params: &[RateProviderParams]) -> Result<(), ContractError> {
    if params.is_empty() {
        return Err(ContractError::RateProviderMissing {});
    }
    if !params.iter().map(|p| &p.asset_info).all_unique() {
        return Err(ContractError::DoublingAssets {});
    }
    Ok(())
}

#[cfg(not(feature = "library"))]
use cosmwasm_std::entry_point;
use cosmwasm_std::{ensure, to_json_binary, Binary, Deps, Env, Uint128};

use astroport::asset::{Asset, AssetInfo, AssetInfoExt};
use astroport::pair::{
    ConfigResponse, PoolResponse, ReverseSimulationResponse, SimulationResponse,
};
use astroport::querier::query_factory_config;

use crate::contract::convertible;
use crate::error::ContractError;
use crate::msg::{ConverterResponse, QueryMsg};
use crate::state::{Config, CONFIG, TOTAL_BURNED, TOTAL_CONVERTED};

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn query(deps: Deps, env: Env, msg: QueryMsg) -> Result<Binary, ContractError> {
    let config = CONFIG.load(deps.storage)?;

    match msg {
        QueryMsg::Pair {} => Ok(to_json_binary(&config.pair_info)?),
        QueryMsg::Pool {} => Ok(to_json_binary(&PoolResponse {
            assets: empty_assets(&config),
            total_share: Uint128::zero(),
        })?),
        QueryMsg::Config {} => {
            let factory_config = query_factory_config(&deps.querier, &config.factory_addr)?;
            Ok(to_json_binary(&ConfigResponse {
                block_time_last: 0,
                params: None,
                owner: factory_config.owner,
                factory_addr: config.factory_addr,
                tracker_addr: None,
            })?)
        }
        QueryMsg::Share { .. } => Ok(to_json_binary(&empty_assets(&config))?),
        QueryMsg::Simulation {
            offer_asset,
            ask_asset_info,
        } => {
            check_direction(&config, &offer_asset.info, ask_asset_info.as_ref())?;
            check_convertible(deps, &env, &config, offer_asset.amount)?;

            Ok(to_json_binary(&SimulationResponse {
                return_amount: offer_asset.amount,
                spread_amount: Uint128::zero(),
                commission_amount: Uint128::zero(),
            })?)
        }
        QueryMsg::ReverseSimulation {
            offer_asset_info,
            ask_asset,
        } => {
            let old = AssetInfo::native(&config.old_astro_denom);
            check_direction(
                &config,
                offer_asset_info.as_ref().unwrap_or(&old),
                Some(&ask_asset.info),
            )?;
            check_convertible(deps, &env, &config, ask_asset.amount)?;

            Ok(to_json_binary(&ReverseSimulationResponse {
                offer_amount: ask_asset.amount,
                spread_amount: Uint128::zero(),
                commission_amount: Uint128::zero(),
            })?)
        }
        QueryMsg::Converter {} => {
            let total_converted = TOTAL_CONVERTED.load(deps.storage)?;
            let left = convertible(&config, total_converted, env.block.time.seconds())
                .unwrap_or_default();

            Ok(to_json_binary(&ConverterResponse {
                owner: config.owner,
                old_astro_denom: config.old_astro_denom,
                new_astro_denom: config.new_astro_denom,
                conversion_end: config.conversion_end,
                max_convertible: config.max_convertible,
                guardians: config.guardians,
                paused: config.paused,
                total_converted,
                total_burned: TOTAL_BURNED.load(deps.storage)?,
                convertible: left,
            })?)
        }
    }
}

fn empty_assets(config: &Config) -> Vec<Asset> {
    config
        .pair_info
        .asset_infos
        .iter()
        .map(|info| info.with_balance(0u128))
        .collect()
}

/// Only old ASTRO in, new ASTRO out.
fn check_direction(
    config: &Config,
    offer: &AssetInfo,
    ask: Option<&AssetInfo>,
) -> Result<(), ContractError> {
    let new = AssetInfo::native(&config.new_astro_denom);
    ensure!(
        *offer == AssetInfo::native(&config.old_astro_denom) && ask.map_or(true, |a| *a == new),
        ContractError::AssetMismatch {
            old: config.old_astro_denom.clone(),
            new: config.new_astro_denom.clone(),
        }
    );

    Ok(())
}

fn check_convertible(
    deps: Deps,
    env: &Env,
    config: &Config,
    amount: Uint128,
) -> Result<(), ContractError> {
    let left = convertible(
        config,
        TOTAL_CONVERTED.load(deps.storage)?,
        env.block.time.seconds(),
    )?;
    ensure!(amount <= left, ContractError::CapExceeded { amount, left });

    Ok(())
}

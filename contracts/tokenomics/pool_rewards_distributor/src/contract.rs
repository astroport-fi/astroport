use cosmwasm_std::{
    attr, coins, ensure, entry_point, to_json_binary, wasm_execute, Api, Binary, Decimal, Deps,
    DepsMut, Env, MessageInfo, Order, Reply, Response, StdError, StdResult, SubMsg, SubMsgResult,
    Uint128,
};
use cw2::{get_contract_version, set_contract_version};
use cw20::{Cw20QueryMsg, TokenInfoResponse};
use cw_utils::nonpayable;

use astroport::asset::{validate_native_denom, AssetInfo, AssetInfoExt};
use astroport::common::{claim_ownership, drop_ownership_proposal, propose_new_owner};
use astroport::incentives::{
    ExecuteMsg as IncentivesExecuteMsg, IncentivesSchedule, InputSchedule, PoolInfoResponse,
    QueryMsg as IncentivesQueryMsg,
};

use crate::error::ContractError;
use crate::msg::{Config, ExecuteMsg, InstantiateMsg, MigrateMsg, PoolOwed, PoolWeight, QueryMsg};
use crate::state::{CONFIG, NEXT_REPLY_ID, OWED, OWNERSHIP_PROPOSAL, SENT};

const CONTRACT_NAME: &str = env!("CARGO_PKG_NAME");
const CONTRACT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Pools on the list, so a distribution stays cheap
pub const MAX_POOLS: usize = 10;

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn instantiate(
    deps: DepsMut,
    _env: Env,
    _info: MessageInfo,
    msg: InstantiateMsg,
) -> Result<Response, ContractError> {
    set_contract_version(deps.storage, CONTRACT_NAME, CONTRACT_VERSION)?;
    validate_native_denom(&msg.reward_denom)?;
    check_pools(deps.api, &msg.pools)?;
    check_min_lp_staked(msg.min_lp_staked)?;

    CONFIG.save(
        deps.storage,
        &Config {
            owner: deps.api.addr_validate(&msg.owner)?,
            incentives: deps.api.addr_validate(&msg.incentives)?,
            reward_denom: msg.reward_denom,
            pools: msg.pools,
            min_lp_staked: msg.min_lp_staked,
        },
    )?;
    NEXT_REPLY_ID.save(deps.storage, &0)?;

    Ok(Response::new().add_attribute("action", "instantiate"))
}

/// An LP token is a tokenfactory denom or a CW20 address
fn check_pools(api: &dyn Api, pools: &[PoolWeight]) -> Result<(), ContractError> {
    ensure!(pools.len() <= MAX_POOLS, ContractError::InvalidPools {});
    for (i, pool) in pools.iter().enumerate() {
        ensure!(
            pool.weight > 0 && !pools[..i].iter().any(|p| p.lp_token == pool.lp_token),
            ContractError::InvalidPools {}
        );
        if api.addr_validate(&pool.lp_token).is_err() {
            validate_native_denom(&pool.lp_token)?;
        }
    }

    Ok(())
}

fn check_min_lp_staked(share: Decimal) -> Result<(), ContractError> {
    ensure!(
        share <= Decimal::one(),
        ContractError::InvalidMinLpStaked {}
    );
    Ok(())
}

/// Total supply of a pool's LP token: a tokenfactory denom or a CW20
fn lp_supply(deps: Deps, lp_token: &str) -> StdResult<Uint128> {
    if lp_token.starts_with("factory/") {
        Ok(deps.querier.query_supply(lp_token)?.amount)
    } else {
        Ok(deps
            .querier
            .query_wasm_smart::<TokenInfoResponse>(lp_token, &Cw20QueryMsg::TokenInfo {})?
            .total_supply)
    }
}

/// Whether enough of the pool's LP supply is staked in Incentives. Incentives gives what is
/// streamed while nobody is staked to whoever stakes first, and a whole schedule to whoever
/// is staked, however little.
fn enough_staked(deps: Deps, config: &Config, lp_token: &str) -> bool {
    let staked = deps
        .querier
        .query_wasm_smart::<PoolInfoResponse>(
            &config.incentives,
            &IncentivesQueryMsg::PoolInfo {
                lp_token: lp_token.to_string(),
            },
        )
        .map(|p| p.total_lp)
        .unwrap_or_default();
    if staked.is_zero() {
        return false;
    }
    lp_supply(deps, lp_token).is_ok_and(|supply| {
        Decimal::checked_from_ratio(staked, supply).is_ok_and(|share| share >= config.min_lp_staked)
    })
}

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn execute(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    msg: ExecuteMsg,
) -> Result<Response, ContractError> {
    match msg {
        ExecuteMsg::Distribute {} => distribute(deps, env, info),
        ExecuteMsg::UpdateConfig {
            incentives,
            pools,
            min_lp_staked,
        } => update_config(deps, info, incentives, pools, min_lp_staked),
        ExecuteMsg::ProposeNewOwner { owner, expires_in } => {
            let config = CONFIG.load(deps.storage)?;
            propose_new_owner(
                deps,
                info,
                env,
                owner,
                expires_in,
                config.owner,
                OWNERSHIP_PROPOSAL,
            )
            .map_err(Into::into)
        }
        ExecuteMsg::DropOwnershipProposal {} => {
            let config = CONFIG.load(deps.storage)?;
            drop_ownership_proposal(deps, info, config.owner, OWNERSHIP_PROPOSAL)
                .map_err(Into::into)
        }
        ExecuteMsg::ClaimOwnership {} => {
            claim_ownership(deps, info, env, OWNERSHIP_PROPOSAL, |deps, new_owner| {
                CONFIG.update::<_, StdError>(deps.storage, |mut config| {
                    config.owner = new_owner;
                    Ok(config)
                })?;
                Ok(())
            })
            .map_err(Into::into)
        }
    }
}

/// Schedules on their way to Incentives are neither owed nor gone from the balance yet, so
/// nothing may be split or re-listed from inside one of them.
fn ensure_idle(deps: Deps) -> Result<(), ContractError> {
    ensure!(SENT.is_empty(deps.storage), ContractError::InProgress {});
    Ok(())
}

fn owed(deps: Deps) -> StdResult<Vec<(String, Uint128)>> {
    OWED.range(deps.storage, None, None, Order::Ascending)
        .collect()
}

fn distribute(deps: DepsMut, env: Env, info: MessageInfo) -> Result<Response, ContractError> {
    let config = CONFIG.load(deps.storage)?;
    ensure_idle(deps.as_ref())?;
    // anything else sent here would be stuck
    ensure!(
        info.funds.iter().all(|c| c.denom == config.reward_denom),
        ContractError::UnexpectedFunds {
            denom: config.reward_denom
        }
    );

    // Whatever isn't owed to a pool yet is new: sent with this call, transferred in before
    // it, or left by a pool taken off the list. With no pools it waits for some.
    let balance = deps
        .querier
        .query_balance(&env.contract.address, &config.reward_denom)?
        .amount;
    let already_owed: Uint128 = owed(deps.as_ref())?.iter().map(|(_, amount)| amount).sum();
    let fresh = balance.checked_sub(already_owed)?;
    let total_weight: u128 = config.pools.iter().map(|p| p.weight as u128).sum();
    let mut left = fresh;
    for (i, pool) in config.pools.iter().enumerate() {
        // the last pool takes the rounding dust
        let part = if i + 1 == config.pools.len() {
            left
        } else {
            fresh.multiply_ratio(pool.weight, total_weight)
        };
        left = left.checked_sub(part)?;
        if !part.is_zero() {
            OWED.update::<_, StdError>(deps.storage, &pool.lp_token, |owed| {
                Ok(owed.unwrap_or_default().checked_add(part)?)
            })?;
        }
    }

    let mut reply_id = NEXT_REPLY_ID.load(deps.storage)?;
    let mut messages = vec![];
    let mut attrs = vec![attr("action", "distribute"), attr("received", fresh)];
    for pool in &config.pools {
        let amount = OWED
            .may_load(deps.storage, &pool.lp_token)?
            .unwrap_or_default();
        if amount.is_zero() {
            continue;
        }
        let schedule = InputSchedule {
            reward: AssetInfo::native(&config.reward_denom).with_balance(amount),
            duration_periods: 1,
        };
        // Incentives wants at least 1 unit per second
        if IncentivesSchedule::from_input(&env, &schedule).is_err()
            || !enough_staked(deps.as_ref(), &config, &pool.lp_token)
        {
            attrs.push(attr("kept", format!("{}:{amount}", pool.lp_token)));
            continue;
        }

        // If Incentives rejects it anyway, the reply gives it back to the pool
        messages.push(SubMsg::reply_always(
            wasm_execute(
                &config.incentives,
                &IncentivesExecuteMsg::Incentivize {
                    lp_token: pool.lp_token.clone(),
                    schedule,
                },
                coins(amount.u128(), &config.reward_denom),
            )?,
            reply_id,
        ));
        OWED.remove(deps.storage, &pool.lp_token);
        SENT.save(deps.storage, reply_id, &(pool.lp_token.clone(), amount))?;
        reply_id = reply_id.wrapping_add(1);
        attrs.push(attr("scheduled", format!("{}:{amount}", pool.lp_token)));
    }
    NEXT_REPLY_ID.save(deps.storage, &reply_id)?;

    Ok(Response::new()
        .add_submessages(messages)
        .add_attributes(attrs))
}

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn reply(deps: DepsMut, _env: Env, msg: Reply) -> Result<Response, ContractError> {
    let (lp_token, amount) = SENT.load(deps.storage, msg.id)?;
    SENT.remove(deps.storage, msg.id);
    match msg.result {
        SubMsgResult::Ok(_) => Ok(Response::new()),
        SubMsgResult::Err(err) => {
            OWED.update::<_, StdError>(deps.storage, &lp_token, |owed| {
                Ok(owed.unwrap_or_default().checked_add(amount)?)
            })?;
            Ok(Response::new().add_attributes([
                attr("action", "schedule_failed"),
                attr("lp_token", lp_token),
                attr("amount", amount),
                attr("error", err),
            ]))
        }
    }
}

fn update_config(
    deps: DepsMut,
    info: MessageInfo,
    incentives: Option<String>,
    pools: Option<Vec<PoolWeight>>,
    min_lp_staked: Option<Decimal>,
) -> Result<Response, ContractError> {
    nonpayable(&info)?;
    ensure_idle(deps.as_ref())?;
    let mut config = CONFIG.load(deps.storage)?;
    ensure!(info.sender == config.owner, ContractError::Unauthorized {});
    let mut attrs = vec![attr("action", "update_config")];

    if let Some(incentives) = incentives {
        config.incentives = deps.api.addr_validate(&incentives)?;
        attrs.push(attr("incentives", &config.incentives));
    }
    if let Some(pools) = pools {
        check_pools(deps.api, &pools)?;
        // what a dropped pool was owed is split again with the next distribution
        for (lp_token, _) in owed(deps.as_ref())? {
            if !pools.iter().any(|p| p.lp_token == lp_token) {
                OWED.remove(deps.storage, &lp_token);
            }
        }
        attrs.push(attr("pools", pools.len().to_string()));
        for pool in &pools {
            attrs.push(attr("pool", format!("{}:{}", pool.lp_token, pool.weight)));
        }
        config.pools = pools;
    }
    if let Some(share) = min_lp_staked {
        check_min_lp_staked(share)?;
        config.min_lp_staked = share;
        attrs.push(attr("min_lp_staked", share.to_string()));
    }
    CONFIG.save(deps.storage, &config)?;

    Ok(Response::new().add_attributes(attrs))
}

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn query(deps: Deps, _env: Env, msg: QueryMsg) -> StdResult<Binary> {
    match msg {
        QueryMsg::Config {} => to_json_binary(&CONFIG.load(deps.storage)?),
        QueryMsg::Owed {} => to_json_binary(
            &owed(deps)?
                .into_iter()
                .map(|(lp_token, amount)| PoolOwed { lp_token, amount })
                .collect::<Vec<_>>(),
        ),
    }
}

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn migrate(deps: DepsMut, _env: Env, _msg: MigrateMsg) -> Result<Response, ContractError> {
    // No earlier version exists yet
    const SUPPORTED: &[&str] = &[];

    let version = get_contract_version(deps.storage)?;
    ensure!(
        version.contract == CONTRACT_NAME && SUPPORTED.contains(&version.version.as_str()),
        ContractError::MigrationError {}
    );
    set_contract_version(deps.storage, CONTRACT_NAME, CONTRACT_VERSION)?;

    Ok(Response::new()
        .add_attribute("previous_contract_version", version.version)
        .add_attribute("new_contract_version", CONTRACT_VERSION))
}

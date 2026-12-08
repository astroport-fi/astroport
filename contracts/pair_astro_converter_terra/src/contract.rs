#[cfg(not(feature = "library"))]
use cosmwasm_std::entry_point;
use cosmwasm_std::{
    attr, coin, coins, ensure, Addr, Api, BankMsg, Binary, CosmosMsg, Decimal, Deps, DepsMut,
    Empty, Env, Fraction, MessageInfo, Response, StdError, StdResult, Uint128,
};
use cw2::{get_contract_version, set_contract_version};
use cw20::{Cw20QueryMsg, TokenInfoResponse};
use cw_storage_plus::Item;
use cw_utils::{must_pay, nonpayable};
use prost::Message;
use serde::{Deserialize, Serialize};

use astroport::asset::{validate_native_denom, AssetInfo, PairInfo};
use astroport::common::{claim_ownership, drop_ownership_proposal, propose_new_owner};
use astroport::pair::{DEFAULT_SLIPPAGE, MAX_ALLOWED_SLIPPAGE};
use astroport::token_factory::tf_mint_msg;

use crate::error::ContractError;
use crate::msg::{ExecuteMsg, InitParams, MigrateMsg};
use crate::state::{Config, CONFIG, OWNERSHIP_PROPOSAL, TOTAL_BURNED, TOTAL_CONVERTED};

const CONTRACT_NAME: &str = env!("CARGO_PKG_NAME");
const CONTRACT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The Astroport pair this contract takes over
const PAIR_CONTRACT_NAME: &str = "astroport-pair";

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct MsgChangeAdmin {
    #[prost(string, tag = "1")]
    pub sender: ::prost::alloc::string::String,
    #[prost(string, tag = "2")]
    pub denom: ::prost::alloc::string::String,
    #[prost(string, tag = "3")]
    pub new_admin: ::prost::alloc::string::String,
}

impl MsgChangeAdmin {
    pub const TYPE_URL: &'static str = "/osmosis.tokenfactory.v1beta1.MsgChangeAdmin";
}

/// The part of an Astroport pair's config that every pair version has. Not `cw_serde`, so
/// the fields that differ between versions are ignored.
#[derive(Serialize, Deserialize)]
struct PairConfig {
    pair_info: PairInfo,
    factory_addr: Addr,
}

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn instantiate(
    _deps: DepsMut,
    _env: Env,
    _info: MessageInfo,
    _msg: Empty,
) -> Result<Response, ContractError> {
    Err(ContractError::NotInstantiable {})
}

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn execute(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    msg: ExecuteMsg,
) -> Result<Response, ContractError> {
    match msg {
        ExecuteMsg::Swap {
            offer_asset,
            ask_asset_info,
            belief_price,
            max_spread,
            to,
        } => {
            let config = CONFIG.load(deps.storage)?;
            let mismatch = || ContractError::AssetMismatch {
                old: config.old_astro_denom.clone(),
                new: config.new_astro_denom.clone(),
            };
            ensure!(
                offer_asset.info == AssetInfo::native(&config.old_astro_denom),
                mismatch()
            );
            if let Some(ask) = ask_asset_info {
                ensure!(
                    ask == AssetInfo::native(&config.new_astro_denom),
                    mismatch()
                );
            }
            let sent = must_pay(&info, &config.old_astro_denom)?;
            ensure!(
                sent == offer_asset.amount,
                ContractError::AmountMismatch {
                    sent,
                    offer: offer_asset.amount
                }
            );
            assert_max_spread(belief_price, max_spread)?;

            convert(deps, env, info.sender, config, sent, to)
        }
        ExecuteMsg::Convert { receiver } => {
            let config = CONFIG.load(deps.storage)?;
            let sent = must_pay(&info, &config.old_astro_denom)?;

            convert(deps, env, info.sender, config, sent, receiver)
        }
        ExecuteMsg::Burn {} => burn(deps, env, info),
        ExecuteMsg::Pause {} => {
            nonpayable(&info)?;
            let mut config = CONFIG.load(deps.storage)?;
            ensure!(
                info.sender == config.owner || config.guardians.contains(&info.sender),
                ContractError::Unauthorized {}
            );
            config.paused = true;
            CONFIG.save(deps.storage, &config)?;

            Ok(Response::new().add_attributes([attr("action", "pause"), attr("by", info.sender)]))
        }
        ExecuteMsg::Unpause {} => {
            nonpayable(&info)?;
            let mut config = CONFIG.load(deps.storage)?;
            ensure!(info.sender == config.owner, ContractError::Unauthorized {});
            config.paused = false;
            CONFIG.save(deps.storage, &config)?;

            Ok(Response::new().add_attribute("action", "unpause"))
        }
        ExecuteMsg::UpdateConfig {
            conversion_end,
            max_convertible,
            add_guardians,
            remove_guardians,
        } => update_config(
            deps,
            env,
            info,
            conversion_end,
            max_convertible,
            add_guardians,
            remove_guardians,
        ),
        ExecuteMsg::ChangeDenomAdmin { new_admin } => {
            nonpayable(&info)?;
            let config = CONFIG.load(deps.storage)?;
            ensure!(info.sender == config.owner, ContractError::Unauthorized {});
            let new_admin = deps.api.addr_validate(&new_admin)?;

            Ok(Response::new()
                .add_message(CosmosMsg::Stargate {
                    type_url: MsgChangeAdmin::TYPE_URL.to_string(),
                    value: Binary::from(
                        MsgChangeAdmin {
                            sender: env.contract.address.to_string(),
                            denom: config.new_astro_denom,
                            new_admin: new_admin.to_string(),
                        }
                        .encode_to_vec(),
                    ),
                })
                .add_attributes([
                    attr("action", "change_denom_admin"),
                    attr("new_admin", new_admin),
                ]))
        }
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

/// The pair's price protection, for a swap that always returns exactly the offer: it fails
/// only when the caller believes the price is better than one to one by more than
/// `max_spread`.
fn assert_max_spread(
    belief_price: Option<Decimal>,
    max_spread: Option<Decimal>,
) -> Result<(), ContractError> {
    let max_spread = max_spread.unwrap_or(DEFAULT_SLIPPAGE.parse()?);
    ensure!(
        max_spread <= MAX_ALLOWED_SLIPPAGE.parse()?,
        ContractError::MaxSpreadAssertion {}
    );
    if let Some(belief_price) = belief_price {
        // expected return per unit offered is 1 / belief_price, against 1 actually returned
        let expected = belief_price
            .inv()
            .ok_or_else(|| StdError::generic_err("Belief price must not be zero!"))?;
        ensure!(
            expected <= Decimal::one() || (expected - Decimal::one()) / expected <= max_spread,
            ContractError::MaxSpreadAssertion {}
        );
    }

    Ok(())
}

/// What can still be converted at `now`, or why nothing can.
pub fn convertible(
    config: &Config,
    total_converted: Uint128,
    now: u64,
) -> Result<Uint128, ContractError> {
    ensure!(!config.paused, ContractError::Paused {});
    ensure!(
        now < config.conversion_end,
        ContractError::Closed {
            end: config.conversion_end
        }
    );

    Ok(config.max_convertible.saturating_sub(total_converted))
}

/// Burns `amount` of the old ASTRO, already received, and mints the same amount of new ASTRO.
fn convert(
    deps: DepsMut,
    env: Env,
    sender: Addr,
    config: Config,
    amount: Uint128,
    receiver: Option<String>,
) -> Result<Response, ContractError> {
    let total_converted = TOTAL_CONVERTED.load(deps.storage)?;
    let left = convertible(&config, total_converted, env.block.time.seconds())?;
    ensure!(amount <= left, ContractError::CapExceeded { amount, left });
    TOTAL_CONVERTED.save(deps.storage, &total_converted.checked_add(amount)?)?;

    let receiver = match receiver {
        Some(receiver) => deps.api.addr_validate(&receiver)?,
        None => sender.clone(),
    };

    Ok(Response::new()
        .add_message(BankMsg::Burn {
            amount: coins(amount.u128(), &config.old_astro_denom),
        })
        .add_messages(tf_mint_msg(
            &env.contract.address,
            coin(amount.u128(), &config.new_astro_denom),
            &receiver,
        ))
        .add_attributes([
            attr("action", "swap"),
            attr("sender", sender),
            attr("receiver", receiver),
            attr("offer_asset", &config.old_astro_denom),
            attr("ask_asset", &config.new_astro_denom),
            attr("offer_amount", amount),
            attr("return_amount", amount),
            attr("spread_amount", "0"),
            attr("commission_amount", "0"),
            attr("maker_fee_amount", "0"),
            attr("fee_share_amount", "0"),
        ]))
}

/// Burns the whole new ASTRO balance. A plain bank burn, so it keeps working if the denom
/// admin moves elsewhere.
fn burn(deps: DepsMut, env: Env, info: MessageInfo) -> Result<Response, ContractError> {
    let config = CONFIG.load(deps.storage)?;
    // anything else sent here would be stuck
    ensure!(
        info.funds.iter().all(|c| c.denom == config.new_astro_denom),
        ContractError::AssetMismatch {
            old: config.old_astro_denom,
            new: config.new_astro_denom,
        }
    );

    let balance = deps
        .querier
        .query_balance(&env.contract.address, &config.new_astro_denom)?
        .amount;
    let mut response = Response::new().add_attributes([
        attr("action", "burn"),
        attr("sender", info.sender),
        attr("burned", balance),
    ]);
    if !balance.is_zero() {
        TOTAL_BURNED
            .update::<_, ContractError>(deps.storage, |total| Ok(total.checked_add(balance)?))?;
        response = response.add_message(BankMsg::Burn {
            amount: coins(balance.u128(), config.new_astro_denom),
        });
    }

    Ok(response)
}

fn update_config(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    conversion_end: Option<u64>,
    max_convertible: Option<Uint128>,
    add_guardians: Option<Vec<String>>,
    remove_guardians: Option<Vec<String>>,
) -> Result<Response, ContractError> {
    nonpayable(&info)?;
    let mut config = CONFIG.load(deps.storage)?;
    ensure!(info.sender == config.owner, ContractError::Unauthorized {});
    let mut attrs = vec![attr("action", "update_config")];

    if let Some(end) = conversion_end {
        // an earlier end closes conversions sooner; it can't be set to a time already gone
        ensure!(
            end > env.block.time.seconds(),
            ContractError::EndInThePast {}
        );
        config.conversion_end = end;
        attrs.push(attr("conversion_end", end.to_string()));
    }
    if let Some(max) = max_convertible {
        let converted = TOTAL_CONVERTED.load(deps.storage)?;
        ensure!(
            max >= converted,
            ContractError::CapBelowConverted { converted }
        );
        config.max_convertible = max;
        attrs.push(attr("max_convertible", max));
    }
    for guardian in validate_addrs(deps.api, &remove_guardians.unwrap_or_default())? {
        config.guardians.retain(|g| *g != guardian);
        attrs.push(attr("remove_guardian", guardian));
    }
    for guardian in validate_addrs(deps.api, &add_guardians.unwrap_or_default())? {
        if !config.guardians.contains(&guardian) {
            attrs.push(attr("add_guardian", &guardian));
            config.guardians.push(guardian);
        }
    }
    CONFIG.save(deps.storage, &config)?;

    Ok(Response::new().add_attributes(attrs))
}

/// Total supply of the pair's LP token: a tokenfactory denom or a CW20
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

fn validate_addrs(api: &dyn Api, addrs: &[String]) -> StdResult<Vec<Addr>> {
    addrs.iter().map(|a| api.addr_validate(a)).collect()
}

/// Turns an empty Astroport pair of the old and the new ASTRO into the converter.
fn init(deps: DepsMut, env: Env, params: InitParams) -> Result<(), ContractError> {
    let pair: PairConfig = Item::new("config").load(deps.storage)?;

    validate_native_denom(&params.old_astro_denom)?;
    validate_native_denom(&params.new_astro_denom)?;
    let old = AssetInfo::native(&params.old_astro_denom);
    let new = AssetInfo::native(&params.new_astro_denom);
    ensure!(
        old != new
            && pair.pair_info.asset_infos.len() == 2
            && pair.pair_info.asset_infos.contains(&old)
            && pair.pair_info.asset_infos.contains(&new),
        ContractError::WrongPairAssets {}
    );
    // Liquidity providers couldn't withdraw anymore. Coins sent to the pair without providing
    // are no one's: old ASTRO stays here for good, new ASTRO goes with the next `burn`.
    let supply = lp_supply(deps.as_ref(), &pair.pair_info.liquidity_token)?;
    ensure!(supply.is_zero(), ContractError::PairHasLiquidity { supply });
    ensure!(
        params.conversion_end > env.block.time.seconds(),
        ContractError::EndInThePast {}
    );

    let mut guardians = vec![];
    for guardian in validate_addrs(deps.api, &params.guardians)? {
        if !guardians.contains(&guardian) {
            guardians.push(guardian);
        }
    }
    CONFIG.save(
        deps.storage,
        &Config {
            pair_info: pair.pair_info,
            factory_addr: pair.factory_addr,
            owner: deps.api.addr_validate(&params.owner)?,
            old_astro_denom: params.old_astro_denom,
            new_astro_denom: params.new_astro_denom,
            conversion_end: params.conversion_end,
            max_convertible: params.max_convertible,
            guardians,
            paused: false,
        },
    )?;
    TOTAL_CONVERTED.save(deps.storage, &Uint128::zero())?;
    TOTAL_BURNED.save(deps.storage, &Uint128::zero())?;

    Ok(())
}

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn migrate(mut deps: DepsMut, env: Env, msg: MigrateMsg) -> Result<Response, ContractError> {
    let version = get_contract_version(deps.storage)?;
    let unsupported = || ContractError::MigrationError {
        contract: version.contract.clone(),
        version: version.version.clone(),
    };

    // No earlier version of the converter exists yet
    ensure!(version.contract == PAIR_CONTRACT_NAME, unsupported());
    init(deps.branch(), env, msg.init.ok_or_else(unsupported)?)?;

    set_contract_version(deps.storage, CONTRACT_NAME, CONTRACT_VERSION)?;

    Ok(Response::new().add_attributes([
        attr("previous_contract_name", version.contract),
        attr("previous_contract_version", version.version),
        attr("new_contract_name", CONTRACT_NAME),
        attr("new_contract_version", CONTRACT_VERSION),
    ]))
}

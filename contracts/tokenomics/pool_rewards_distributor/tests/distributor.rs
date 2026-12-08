use cosmwasm_schema::cw_serde;
use cosmwasm_std::{
    coins, to_json_binary, wasm_execute, Addr, Binary, Decimal, Deps, DepsMut, Empty, Env,
    MessageInfo, Response, StdError, StdResult, Timestamp, Uint128,
};
use cw_storage_plus::{Item, Map};

use astroport::incentives::{
    ExecuteMsg as IncentivesExecuteMsg, PoolInfoResponse, QueryMsg as IncentivesQueryMsg,
    EPOCHS_START, EPOCH_LENGTH,
};
use astroport_pool_rewards_distributor::contract::MAX_POOLS;
use astroport_pool_rewards_distributor::error::ContractError;
use astroport_pool_rewards_distributor::msg::{
    Config, ExecuteMsg, InstantiateMsg, PoolOwed, PoolWeight, QueryMsg,
};
use astroport_test::cw_multi_test::{
    App, AppBuilder, AppResponse, BankSudo, Contract, ContractWrapper, Executor,
};

const LUNA: &str = "uluna";
const OWNER: &str = "satellite";
const WEEK: u64 = EPOCH_LENGTH;
/// A Sunday 23:00 UTC, an hour before an epoch starts
const SUNDAY: u64 = EPOCHS_START + 100 * WEEK - 3600;
/// Seconds a schedule made on `SUNDAY` runs for: the hour left plus one epoch
const RUN: u128 = (WEEK + 3600) as u128;

const ASTRO_LUNA: &str = "factory/astro_luna/astroport/share";
const YASTRO_LUNA: &str = "factory/yastro_luna/astroport/share";
const LUNA_USDC: &str = "factory/luna_usdc/astroport/share";

// An Incentives stand-in: keeps what it is given per pool, rejects the pools it is told to,
// and reports the staked LP it is told about
const STAKED: Map<&str, Uint128> = Map::new("staked");
const REJECT: Map<&str, ()> = Map::new("reject");
const SCHEDULED: Map<&str, Uint128> = Map::new("scheduled");
const CALLS: Item<u64> = Item::new("calls");
/// A contract to call `distribute` on from inside every schedule
const REENTER: Item<String> = Item::new("reenter");

#[cw_serde]
enum MockSetup {
    Staked { lp_token: String, amount: Uint128 },
    Reject { lp_token: String, reject: bool },
    Reenter { distributor: Option<String> },
}

#[cw_serde]
#[serde(untagged)]
enum MockExecute {
    Setup(MockSetup),
    Incentives(IncentivesExecuteMsg),
}

fn mock_incentives() -> Box<dyn Contract<Empty>> {
    fn instantiate(deps: DepsMut, _: Env, _: MessageInfo, _: Empty) -> StdResult<Response> {
        CALLS.save(deps.storage, &0)?;
        Ok(Response::new())
    }
    fn execute(deps: DepsMut, _: Env, info: MessageInfo, msg: MockExecute) -> StdResult<Response> {
        match msg {
            MockExecute::Setup(MockSetup::Staked { lp_token, amount }) => {
                STAKED.save(deps.storage, &lp_token, &amount)?
            }
            MockExecute::Setup(MockSetup::Reject { lp_token, reject }) => {
                if reject {
                    REJECT.save(deps.storage, &lp_token, &())?
                } else {
                    REJECT.remove(deps.storage, &lp_token)
                }
            }
            MockExecute::Setup(MockSetup::Reenter { distributor }) => match distributor {
                Some(distributor) => REENTER.save(deps.storage, &distributor)?,
                None => REENTER.remove(deps.storage),
            },
            MockExecute::Incentives(IncentivesExecuteMsg::Incentivize { lp_token, schedule }) => {
                if REJECT.has(deps.storage, &lp_token) {
                    return Err(StdError::generic_err("rejected"));
                }
                // one week, and the funds match the schedule
                assert_eq!(schedule.duration_periods, 1);
                assert_eq!(info.funds, coins(schedule.reward.amount.u128(), LUNA));
                SCHEDULED.update::<_, StdError>(deps.storage, &lp_token, |s| {
                    Ok(s.unwrap_or_default() + schedule.reward.amount)
                })?;
                CALLS.update::<_, StdError>(deps.storage, |c| Ok(c + 1))?;
                if let Some(distributor) = REENTER.may_load(deps.storage)? {
                    return Ok(Response::new().add_message(wasm_execute(
                        distributor,
                        &ExecuteMsg::Distribute {},
                        vec![],
                    )?));
                }
            }
            MockExecute::Incentives(_) => return Err(StdError::generic_err("unexpected")),
        }
        Ok(Response::new())
    }
    fn query(deps: Deps, _: Env, msg: IncentivesQueryMsg) -> StdResult<Binary> {
        match msg {
            IncentivesQueryMsg::PoolInfo { lp_token } => to_json_binary(&PoolInfoResponse {
                total_lp: STAKED
                    .may_load(deps.storage, &lp_token)?
                    .ok_or_else(|| StdError::generic_err("unknown pool"))?,
                rewards: vec![],
                last_update_ts: 0,
            }),
            _ => Err(StdError::generic_err("unexpected")),
        }
    }
    Box::new(ContractWrapper::new_with_empty(execute, instantiate, query))
}

fn distributor_contract() -> Box<dyn Contract<Empty>> {
    Box::new(
        ContractWrapper::new_with_empty(
            astroport_pool_rewards_distributor::contract::execute,
            astroport_pool_rewards_distributor::contract::instantiate,
            astroport_pool_rewards_distributor::contract::query,
        )
        .with_reply_empty(astroport_pool_rewards_distributor::contract::reply)
        .with_migrate_empty(astroport_pool_rewards_distributor::contract::migrate),
    )
}

fn weights(pools: &[(&str, u64)]) -> Vec<PoolWeight> {
    pools
        .iter()
        .map(|(lp_token, weight)| PoolWeight {
            lp_token: lp_token.to_string(),
            weight: *weight,
        })
        .collect()
}

struct Suite {
    app: App,
    distributor: Addr,
    incentives: Addr,
    code: u64,
}

impl Suite {
    /// 40% each to the two ASTRO pools and 20% to LUNA-USDC, all with LP staked
    fn new() -> Self {
        let mut suite = Self::with_pools(weights(&[
            (ASTRO_LUNA, 40),
            (YASTRO_LUNA, 40),
            (LUNA_USDC, 20),
        ]));
        for lp in [ASTRO_LUNA, YASTRO_LUNA, LUNA_USDC] {
            suite.set_staked(lp, 1_000);
        }
        suite
    }

    fn with_pools(pools: Vec<PoolWeight>) -> Self {
        let mut app = AppBuilder::new().build(|_, _, _| {});
        app.update_block(|b| b.time = Timestamp::from_seconds(SUNDAY));
        let incentives_code = app.store_code(mock_incentives());
        let incentives = app
            .instantiate_contract(
                incentives_code,
                Addr::unchecked(OWNER),
                &Empty {},
                &[],
                "incentives",
                None,
            )
            .unwrap();
        let code = app.store_code(distributor_contract());
        let distributor = app
            .instantiate_contract(
                code,
                Addr::unchecked(OWNER),
                &InstantiateMsg {
                    owner: OWNER.to_string(),
                    incentives: incentives.to_string(),
                    reward_denom: LUNA.to_string(),
                    pools,
                    min_lp_staked: Decimal::permille(1),
                },
                &[],
                "distributor",
                Some(OWNER.to_string()),
            )
            .unwrap();
        let mut suite = Suite {
            app,
            distributor,
            incentives,
            code,
        };
        // every pool has 1000 LP tokens in existence
        for lp in [ASTRO_LUNA, YASTRO_LUNA, LUNA_USDC] {
            suite.mint("lp_holder", 1_000, lp);
        }
        suite
    }

    fn mint(&mut self, to: &str, amount: u128, denom: &str) {
        self.app
            .sudo(
                BankSudo::Mint {
                    to_address: to.to_string(),
                    amount: coins(amount, denom),
                }
                .into(),
            )
            .unwrap();
    }

    fn setup(&mut self, msg: MockSetup) {
        self.app
            .execute_contract(
                Addr::unchecked(OWNER),
                self.incentives.clone(),
                &MockExecute::Setup(msg),
                &[],
            )
            .unwrap();
    }

    fn set_staked(&mut self, lp_token: &str, amount: u128) {
        self.setup(MockSetup::Staked {
            lp_token: lp_token.to_string(),
            amount: amount.into(),
        });
    }

    fn set_reject(&mut self, lp_token: &str, reject: bool) {
        self.setup(MockSetup::Reject {
            lp_token: lp_token.to_string(),
            reject,
        });
    }

    fn exec(&mut self, sender: &str, msg: &ExecuteMsg) -> anyhow::Result<AppResponse> {
        self.app
            .execute_contract(Addr::unchecked(sender), self.distributor.clone(), msg, &[])
    }

    /// The Maker depositing `amount` LUNA
    fn deposit(&mut self, amount: u128) -> anyhow::Result<AppResponse> {
        self.mint("maker", amount, LUNA);
        self.app.execute_contract(
            Addr::unchecked("maker"),
            self.distributor.clone(),
            &ExecuteMsg::Distribute {},
            &coins(amount, LUNA),
        )
    }

    fn distribute(&mut self) -> anyhow::Result<AppResponse> {
        self.exec("anyone", &ExecuteMsg::Distribute {})
    }

    fn set_pools(&mut self, pools: &[(&str, u64)]) -> anyhow::Result<AppResponse> {
        self.exec(
            OWNER,
            &ExecuteMsg::UpdateConfig {
                incentives: None,
                pools: Some(weights(pools)),
                min_lp_staked: None,
            },
        )
    }

    fn scheduled(&self, lp_token: &str) -> u128 {
        self.app
            .wrap()
            .query_wasm_raw(&self.incentives, SCHEDULED.key(lp_token).to_vec())
            .unwrap()
            .map(|raw| cosmwasm_std::from_json::<Uint128>(raw).unwrap().u128())
            .unwrap_or_default()
    }

    fn owed(&self) -> Vec<(String, u128)> {
        self.app
            .wrap()
            .query_wasm_smart::<Vec<PoolOwed>>(&self.distributor, &QueryMsg::Owed {})
            .unwrap()
            .into_iter()
            .map(|o| (o.lp_token, o.amount.u128()))
            .collect()
    }

    fn held(&self) -> u128 {
        self.app
            .wrap()
            .query_balance(&self.distributor, LUNA)
            .unwrap()
            .amount
            .u128()
    }
}

fn err(e: anyhow::Error) -> ContractError {
    e.downcast().unwrap()
}

#[test]
fn splits_by_weight_and_schedules_everything() {
    let mut s = Suite::new();
    let amount = 10 * RUN;
    s.deposit(amount).unwrap();

    assert_eq!(s.scheduled(ASTRO_LUNA), 4 * RUN);
    assert_eq!(s.scheduled(YASTRO_LUNA), 4 * RUN);
    assert_eq!(s.scheduled(LUNA_USDC), 2 * RUN);
    assert_eq!(s.held(), 0);
    assert!(s.owed().is_empty());

    // a plain transfer is split by the next call, from anyone
    s.mint(s.distributor.clone().as_str(), amount, LUNA);
    s.distribute().unwrap();
    assert_eq!(s.scheduled(ASTRO_LUNA), 8 * RUN);
    assert_eq!(s.held(), 0);

    // nothing new is fine; anything but the reward denom is refused
    s.distribute().unwrap();
    s.mint("maker", 5, "ibc/usdc");
    let e = s
        .app
        .execute_contract(
            Addr::unchecked("maker"),
            s.distributor.clone(),
            &ExecuteMsg::Distribute {},
            &coins(5, "ibc/usdc"),
        )
        .unwrap_err();
    assert_eq!(
        err(e),
        ContractError::UnexpectedFunds {
            denom: LUNA.to_string()
        }
    );
}

#[test]
fn rounding_dust_goes_to_the_last_pool() {
    let mut s = Suite::with_pools(weights(&[
        (ASTRO_LUNA, 1),
        (YASTRO_LUNA, 1),
        (LUNA_USDC, 1),
    ]));
    for lp in [ASTRO_LUNA, YASTRO_LUNA, LUNA_USDC] {
        s.set_staked(lp, 1);
    }
    s.deposit(3 * RUN + 2).unwrap();
    assert_eq!(s.scheduled(ASTRO_LUNA), RUN);
    assert_eq!(s.scheduled(YASTRO_LUNA), RUN);
    assert_eq!(s.scheduled(LUNA_USDC), RUN + 2);
    assert_eq!(s.held(), 0);
}

#[test]
fn a_part_too_small_to_schedule_waits_until_it_adds_up() {
    let mut s = Suite::new();
    // LUNA-USDC's fifth is one unit short of a unit per second
    s.deposit(5 * RUN - 5).unwrap();
    assert_eq!(s.scheduled(ASTRO_LUNA), 2 * RUN - 2);
    assert_eq!(s.scheduled(LUNA_USDC), 0);
    assert_eq!(s.owed(), vec![(LUNA_USDC.to_string(), RUN - 1)]);
    assert_eq!(s.held(), RUN - 1);

    // the next deposit tops it up, and its own part is only what is new
    s.deposit(5 * RUN).unwrap();
    assert_eq!(s.scheduled(LUNA_USDC), 2 * RUN - 1);
    assert_eq!(s.scheduled(ASTRO_LUNA), 4 * RUN - 2);
    assert!(s.owed().is_empty());
    assert_eq!(s.held(), 0);
}

#[test]
fn nothing_is_scheduled_for_a_pool_with_nobody_staked() {
    let mut s = Suite::new();
    s.set_staked(YASTRO_LUNA, 0);
    s.deposit(10 * RUN).unwrap();
    assert_eq!(s.scheduled(YASTRO_LUNA), 0);
    assert_eq!(s.scheduled(ASTRO_LUNA), 4 * RUN);
    assert_eq!(s.owed(), vec![(YASTRO_LUNA.to_string(), 4 * RUN)]);

    // once someone stakes, anyone can send it on
    s.set_staked(YASTRO_LUNA, 1);
    s.distribute().unwrap();
    assert_eq!(s.scheduled(YASTRO_LUNA), 4 * RUN);
    assert!(s.owed().is_empty());
}

#[test]
fn a_few_units_staked_are_not_enough() {
    let mut s = Suite::new();
    // one staker with 9 of the 10000 LP tokens there are now: under the 0.1% asked for
    s.mint("lp_holder", 9_000, YASTRO_LUNA);
    s.set_staked(YASTRO_LUNA, 9);
    s.deposit(10 * RUN).unwrap();
    assert_eq!(s.scheduled(YASTRO_LUNA), 0);
    assert_eq!(s.owed(), vec![(YASTRO_LUNA.to_string(), 4 * RUN)]);

    s.set_staked(YASTRO_LUNA, 10);
    s.distribute().unwrap();
    assert_eq!(s.scheduled(YASTRO_LUNA), 4 * RUN);

    // the owner sets the share, up to all of it
    let set = |share: Decimal| ExecuteMsg::UpdateConfig {
        incentives: None,
        pools: None,
        min_lp_staked: Some(share),
    };
    assert_eq!(
        err(s.exec(OWNER, &set(Decimal::percent(101))).unwrap_err()),
        ContractError::InvalidMinLpStaked {}
    );
    assert_eq!(
        err(s.exec("anyone", &set(Decimal::one())).unwrap_err()),
        ContractError::Unauthorized {}
    );
    // only the pools whose LP is all staked get theirs now
    s.exec(OWNER, &set(Decimal::one())).unwrap();
    s.deposit(10 * RUN).unwrap();
    assert_eq!(s.scheduled(ASTRO_LUNA), 8 * RUN);
    assert_eq!(s.scheduled(YASTRO_LUNA), 4 * RUN);
    assert_eq!(s.owed(), vec![(YASTRO_LUNA.to_string(), 4 * RUN)]);
}

#[test]
fn nothing_is_split_from_inside_a_schedule() {
    let mut s = Suite::new();
    let distributor = s.distributor.to_string();
    s.setup(MockSetup::Reenter {
        distributor: Some(distributor),
    });

    // While the first pool is being scheduled the other two parts are still in the balance.
    // An Incentives that calls back is refused, so its schedules fail and every part stays
    // owed, once.
    s.deposit(10 * RUN).unwrap();
    assert_eq!(s.scheduled(ASTRO_LUNA), 0);
    assert_eq!(
        s.owed(),
        vec![
            (ASTRO_LUNA.to_string(), 4 * RUN),
            (LUNA_USDC.to_string(), 2 * RUN),
            (YASTRO_LUNA.to_string(), 4 * RUN)
        ]
    );
    assert_eq!(s.held(), 10 * RUN);

    s.setup(MockSetup::Reenter { distributor: None });
    s.distribute().unwrap();
    assert_eq!(s.scheduled(ASTRO_LUNA), 4 * RUN);
    assert_eq!(s.scheduled(YASTRO_LUNA), 4 * RUN);
    assert_eq!(s.scheduled(LUNA_USDC), 2 * RUN);
    assert_eq!(s.held(), 0);
    assert!(s.owed().is_empty());
}

#[test]
fn a_pool_incentives_rejects_or_does_not_know_keeps_its_part() {
    let mut s = Suite::with_pools(weights(&[
        (ASTRO_LUNA, 40),
        (YASTRO_LUNA, 40),
        ("factory/unknown/astroport/share", 20),
    ]));
    s.set_staked(ASTRO_LUNA, 1);
    s.set_staked(YASTRO_LUNA, 1);
    s.set_reject(ASTRO_LUNA, true);

    // one pool failing doesn't hold up the others
    s.deposit(10 * RUN).unwrap();
    assert_eq!(s.scheduled(ASTRO_LUNA), 0);
    assert_eq!(s.scheduled(YASTRO_LUNA), 4 * RUN);
    assert_eq!(
        s.owed(),
        vec![
            (ASTRO_LUNA.to_string(), 4 * RUN),
            ("factory/unknown/astroport/share".to_string(), 2 * RUN)
        ]
    );
    assert_eq!(s.held(), 6 * RUN);

    // what is owed isn't split a second time
    s.distribute().unwrap();
    assert_eq!(s.scheduled(YASTRO_LUNA), 4 * RUN);
    assert_eq!(s.held(), 6 * RUN);

    s.set_reject(ASTRO_LUNA, false);
    s.distribute().unwrap();
    assert_eq!(s.scheduled(ASTRO_LUNA), 4 * RUN);
    assert_eq!(s.held(), 2 * RUN);
}

#[test]
fn changing_the_pools() {
    let mut s = Suite::new();
    s.set_staked(LUNA_USDC, 0);
    s.deposit(10 * RUN).unwrap();
    assert_eq!(s.owed(), vec![(LUNA_USDC.to_string(), 2 * RUN)]);

    let e = s.exec(
        "anyone",
        &ExecuteMsg::UpdateConfig {
            incentives: None,
            pools: Some(vec![]),
            min_lp_staked: None,
        },
    );
    assert_eq!(err(e.unwrap_err()), ContractError::Unauthorized {});
    for bad in [
        vec![(ASTRO_LUNA, 0)],
        vec![(ASTRO_LUNA, 1), (ASTRO_LUNA, 2)],
        vec![("lp", 1); MAX_POOLS + 1],
    ] {
        s.set_pools(&bad).unwrap_err();
    }

    // LUNA-USDC is dropped: what it was owed is split again between the two left
    s.set_pools(&[(ASTRO_LUNA, 1), (YASTRO_LUNA, 1)]).unwrap();
    assert!(s.owed().is_empty());
    s.distribute().unwrap();
    assert_eq!(s.scheduled(ASTRO_LUNA), 5 * RUN);
    assert_eq!(s.scheduled(YASTRO_LUNA), 5 * RUN);
    assert_eq!(s.held(), 0);

    // with no pools the rewards wait for some
    s.set_pools(&[]).unwrap();
    s.deposit(4 * RUN).unwrap();
    assert_eq!(s.held(), 4 * RUN);
    assert!(s.owed().is_empty());
    s.set_pools(&[(ASTRO_LUNA, 3), (YASTRO_LUNA, 1)]).unwrap();
    s.distribute().unwrap();
    assert_eq!(s.scheduled(ASTRO_LUNA), 8 * RUN);
    assert_eq!(s.scheduled(YASTRO_LUNA), 6 * RUN);

    let config: Config = s
        .app
        .wrap()
        .query_wasm_smart(&s.distributor, &QueryMsg::Config {})
        .unwrap();
    assert_eq!(config.pools, weights(&[(ASTRO_LUNA, 3), (YASTRO_LUNA, 1)]));
    assert_eq!(config.reward_denom, LUNA);
}

#[test]
fn ownership_and_migration() {
    let mut s = Suite::new();
    s.exec(
        "anyone",
        &ExecuteMsg::ProposeNewOwner {
            owner: "new_owner".to_string(),
            expires_in: 100,
        },
    )
    .unwrap_err();
    s.exec(
        OWNER,
        &ExecuteMsg::ProposeNewOwner {
            owner: "new_owner".to_string(),
            expires_in: 100,
        },
    )
    .unwrap();
    s.exec("new_owner", &ExecuteMsg::ClaimOwnership {}).unwrap();
    s.set_pools(&[]).unwrap_err();

    let (distributor, code) = (s.distributor.clone(), s.code);
    let e = s
        .app
        .migrate_contract(
            Addr::unchecked(OWNER),
            distributor,
            &astroport_pool_rewards_distributor::msg::MigrateMsg {},
            code,
        )
        .unwrap_err();
    assert_eq!(err(e), ContractError::MigrationError {});
}

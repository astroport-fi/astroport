#![cfg(not(tarpaulin_include))]
#![allow(dead_code)]

use std::collections::HashMap;

use anyhow::Result as AnyResult;

use astroport_test::coins::TestCoin;
use astroport_test::cw_multi_test::{AppBuilder, AppResponse, Contract, ContractWrapper, Executor};
use astroport_test::modules::stargate::{MockStargate, StargateApp as TestApp};
use cosmwasm_schema::cw_serde;
use cosmwasm_std::{
    coin, to_json_binary, Addr, Binary, Coin, Decimal, Deps, DepsMut, Empty, Env, MessageInfo,
    Response, StdResult, Uint128,
};
use cw20::{BalanceResponse, Cw20Coin, Cw20ExecuteMsg, Cw20QueryMsg};
use derivative::Derivative;
use itertools::Itertools;

use astroport::asset::{native_asset_info, token_asset_info, Asset, AssetInfo, PairInfo};
use astroport::factory::{PairConfig, PairType};
use astroport::observation::OracleObservation;
use astroport::pair::{
    ConfigResponse, CumulativePricesResponse, Cw20HookMsg, ExecuteMsg, InstantiateMsg, QueryMsg,
    ReverseSimulationResponse, SimulationResponse,
};
use astroport_pair_lsd::contract::{execute, instantiate, query, reply};
use astroport_pair_lsd::msg::{
    LsdPoolConfig, LsdPoolParams, LsdPoolUpdateParams, RateProviderParams,
};

pub const NATIVE_TOKEN_PRECISION: u8 = 6;
const INIT_BALANCE: u128 = 1_000_000_000_000;

pub const ERIS_HUB: &str = r#"{"total_ustake":"15106068476517","total_uluna":"37964472138516","exchange_rate":"RATE","unlocked_coins":[{"denom":"uluna","amount":"2028140551"}],"unbonding":"2678706468625","available":"64170153428","tvl_uluna":"40707348760569"}"#;
pub const ERIS_ARB_VAULT: &str = r#"{"exchange_rate":"RATE","total_lp_supply":"1375891318014","balances":{"tvl_utoken":"4408310430093","vault_total":"4392419673704","vault_available":"1100706416720","vault_takeable":"1084815660331","locked_user_withdrawls":"15890756389","lsd_unbonding":"2459325797580","lsd_withdrawable":"0","lsd_xvalue":"848278215793","details":null},"details":null}"#;
pub const STADER: &str = r#"{"state":{"total_staked":"343421056489","exchange_rate":"RATE","last_reconciled_batch_id":227,"current_undelegation_batch_id":229,"last_undelegation_time":"1795771118905349411","last_reinvest_time":"1795771118905349411","validators":["terravaloper1lelhxdzwn9ddecv6sv0kcxj5tguurxnzcfs5wf","terravaloper188e99yz54744uhr8xjfxmmplhnuw75xea55zfp"],"reconciled_funds_to_withdraw":"0"}}"#;
pub const PRISM_HUB: &str = r#"{"exchange_rate":"RATE","total_bond_amount":"65105321520","last_index_modification":1796853799,"principle_balance_before_exchange_update":"2361460342","prev_hub_balance":"13810008405","actual_unbonded_amount":"0","last_unbonded_time":1795606240,"last_processed_batch":107}"#;
pub const STEAK_HUB: &str = r#"{"total_usteak":"1226303390341","total_native":"2170377325109","exchange_rate":"RATE","unlocked_coins":[]}"#;

pub fn rate_response(template: &str, rate: &str) -> String {
    template.replace("RATE", rate)
}

pub struct RateSource {
    pub coin: TestCoin,
    pub template: &'static str,
    pub rate: &'static str,
    pub max_daily_increase: Decimal,
    pub max_daily_decrease: Decimal,
}

impl RateSource {
    pub fn new(coin: &TestCoin, template: &'static str, rate: &'static str) -> Self {
        Self {
            coin: coin.clone(),
            template,
            rate,
            max_daily_increase: Decimal::permille(5),
            max_daily_decrease: Decimal::permille(5),
        }
    }
}

#[cw_serde]
pub struct SetResponse {
    pub response: String,
}

#[cw_serde]
pub enum HubQuery {
    State {},
}

fn hub_set(deps: DepsMut, _: Env, _: MessageInfo, msg: SetResponse) -> StdResult<Response> {
    deps.storage.set(b"response", msg.response.as_bytes());
    Ok(Response::new())
}

fn hub_query(deps: Deps, _: Env, _: HubQuery) -> StdResult<Binary> {
    Ok(Binary::from(deps.storage.get(b"response").unwrap()))
}

fn hub_contract() -> Box<dyn Contract<Empty>> {
    Box::new(ContractWrapper::new_with_empty(hub_set, hub_set, hub_query))
}

pub fn init_native_coins(test_coins: &[TestCoin]) -> Vec<Coin> {
    test_coins
        .iter()
        .filter_map(|test_coin| match test_coin {
            TestCoin::Native(name) => {
                let init_balance = INIT_BALANCE * 10u128.pow(NATIVE_TOKEN_PRECISION as u32);
                Some(coin(init_balance, name))
            }
            _ => None,
        })
        .collect()
}

fn token_contract() -> Box<dyn Contract<Empty>> {
    Box::new(ContractWrapper::new_with_empty(
        cw20_base::contract::execute,
        cw20_base::contract::instantiate,
        cw20_base::contract::query,
    ))
}

fn pair_contract() -> Box<dyn Contract<Empty>> {
    Box::new(ContractWrapper::new_with_empty(execute, instantiate, query).with_reply_empty(reply))
}

fn factory_contract() -> Box<dyn Contract<Empty>> {
    Box::new(
        ContractWrapper::new_with_empty(
            astroport_factory::contract::execute,
            astroport_factory::contract::instantiate,
            astroport_factory::contract::query,
        )
        .with_reply_empty(astroport_factory::contract::reply),
    )
}

fn store_coin_registry_code() -> Box<dyn Contract<Empty>> {
    Box::new(ContractWrapper::new_with_empty(
        astroport_native_coin_registry::contract::execute,
        astroport_native_coin_registry::contract::instantiate,
        astroport_native_coin_registry::contract::query,
    ))
}

pub fn lsd_pair_type() -> PairType {
    PairType::Custom("lsd".to_string())
}

#[derive(Derivative)]
#[derivative(Debug)]
pub struct Helper {
    #[derivative(Debug = "ignore")]
    pub app: TestApp,
    pub owner: Addr,
    pub maker: Addr,
    pub assets: HashMap<TestCoin, AssetInfo>,
    pub hubs: HashMap<TestCoin, Addr>,
    pub factory: Addr,
    pub pair_addr: Addr,
    pub lp_token: String,
}

pub struct Setup {
    pub test_coins: Vec<TestCoin>,
    pub amp: u64,
    pub fee_bps: u16,
    pub rates: Vec<RateSource>,
    pub registered: bool,
}

impl Helper {
    pub fn new(owner: &Addr, setup: Setup) -> AnyResult<Self> {
        let Setup {
            test_coins,
            amp,
            fee_bps,
            rates,
            registered,
        } = setup;
        let maker = Addr::unchecked("maker");

        let mut app = AppBuilder::new_custom()
            .with_stargate(MockStargate::default())
            .build(|router, _, storage| {
                router
                    .bank
                    .init_balance(storage, owner, init_native_coins(&test_coins))
                    .unwrap()
            });

        let mut asset_infos_vec: Vec<_> = test_coins
            .clone()
            .into_iter()
            .filter_map(|coin| Some((coin.clone(), native_asset_info(coin.denom()?))))
            .collect();

        let token_code_id = app.store_code(token_contract());

        test_coins.clone().into_iter().for_each(|coin| {
            if let Some((name, decimals)) = coin.cw20_init_data() {
                let token_addr = Self::init_token(&mut app, token_code_id, name, decimals, owner);
                asset_infos_vec.push((coin, token_asset_info(token_addr)))
            }
        });
        let assets: HashMap<_, _> = asset_infos_vec.clone().into_iter().collect();

        let coin_registry_id = app.store_code(store_coin_registry_code());
        let coin_registry_address = app
            .instantiate_contract(
                coin_registry_id,
                owner.clone(),
                &astroport::native_coin_registry::InstantiateMsg {
                    owner: owner.to_string(),
                },
                &[],
                "Coin registry",
                None,
            )
            .unwrap();

        app.execute_contract(
            owner.clone(),
            coin_registry_address.clone(),
            &astroport::native_coin_registry::ExecuteMsg::Add {
                native_coins: vec![("uluna".to_string(), 6), ("stluna".to_string(), 6)],
            },
            &[],
        )
        .unwrap();

        let hub_code_id = app.store_code(hub_contract());
        let mut hubs = HashMap::new();
        let mut rate_providers = vec![];
        for source in rates {
            let hub = app
                .instantiate_contract(
                    hub_code_id,
                    owner.clone(),
                    &SetResponse {
                        response: rate_response(source.template, source.rate),
                    },
                    &[],
                    "hub",
                    None,
                )
                .unwrap();
            rate_providers.push(RateProviderParams {
                asset_info: assets[&source.coin].clone(),
                contract: hub.to_string(),
                query: to_json_binary(&HubQuery::State {}).unwrap(),
                max_daily_increase: source.max_daily_increase,
                max_daily_decrease: source.max_daily_decrease,
            });
            hubs.insert(source.coin, hub);
        }

        let pair_code_id = app.store_code(pair_contract());
        let factory_code_id = app.store_code(factory_contract());

        let init_msg = astroport::factory::InstantiateMsg {
            fee_address: Some(maker.to_string()),
            pair_configs: vec![PairConfig {
                code_id: pair_code_id,
                maker_fee_bps: 5000,
                total_fee_bps: 0,
                pair_type: if registered {
                    lsd_pair_type()
                } else {
                    PairType::Stable {}
                },
                is_disabled: false,
                is_generator_disabled: false,
                permissioned: false,
                whitelist: None,
            }],
            token_code_id,
            generator_address: None,
            owner: owner.to_string(),
            whitelist_code_id: 234u64,
            coin_registry_address: coin_registry_address.to_string(),
            tracker_config: None,
        };

        let factory = app.instantiate_contract(
            factory_code_id,
            owner.clone(),
            &init_msg,
            &[],
            "FACTORY",
            None,
        )?;

        let asset_infos = asset_infos_vec
            .into_iter()
            .map(|(_, asset_info)| asset_info)
            .collect_vec();
        let init_params = Some(
            to_json_binary(&LsdPoolParams {
                amp,
                owner: None,
                fee_bps,
                rate_providers,
            })
            .unwrap(),
        );

        let pair_info: PairInfo = if registered {
            app.execute_contract(
                owner.clone(),
                factory.clone(),
                &astroport::factory::ExecuteMsg::CreatePair {
                    pair_type: lsd_pair_type(),
                    asset_infos: asset_infos.clone(),
                    init_params,
                },
                &[],
            )?;
            app.wrap().query_wasm_smart(
                &factory,
                &astroport::factory::QueryMsg::Pair { asset_infos },
            )?
        } else {
            let pair_addr = app.instantiate_contract(
                pair_code_id,
                owner.clone(),
                &InstantiateMsg {
                    pair_type: lsd_pair_type(),
                    asset_infos,
                    token_code_id,
                    factory_addr: factory.to_string(),
                    init_params,
                },
                &[],
                "LSD pair",
                None,
            )?;
            app.wrap()
                .query_wasm_smart(&pair_addr, &QueryMsg::Pair {})?
        };

        Ok(Self {
            app,
            owner: owner.clone(),
            maker,
            assets,
            hubs,
            factory,
            pair_addr: pair_info.contract_addr,
            lp_token: pair_info.liquidity_token,
        })
    }

    pub fn asset(&self, coin: &TestCoin, amount: u128) -> Asset {
        Asset {
            info: self.assets[coin].clone(),
            amount: amount.into(),
        }
    }

    pub fn set_rate(&mut self, coin: &TestCoin, template: &str, rate: &str) {
        self.app
            .execute_contract(
                self.owner.clone(),
                self.hubs[coin].clone(),
                &SetResponse {
                    response: rate_response(template, rate),
                },
                &[],
            )
            .unwrap();
    }

    pub fn update_config(
        &mut self,
        sender: &Addr,
        params: &LsdPoolUpdateParams,
    ) -> AnyResult<AppResponse> {
        self.app.execute_contract(
            sender.clone(),
            self.pair_addr.clone(),
            &ExecuteMsg::UpdateConfig {
                params: to_json_binary(params).unwrap(),
            },
            &[],
        )
    }

    pub fn query_config(&self) -> LsdPoolConfig {
        let resp: ConfigResponse = self
            .app
            .wrap()
            .query_wasm_smart(&self.pair_addr, &QueryMsg::Config {})
            .unwrap();
        cosmwasm_std::from_json(resp.params.unwrap()).unwrap()
    }

    pub fn query_d(&self) -> StdResult<Uint128> {
        self.app
            .wrap()
            .query_wasm_smart(&self.pair_addr, &QueryMsg::QueryComputeD {})
    }

    pub fn simulate_provide(&self, assets: &[Asset]) -> StdResult<Uint128> {
        self.app.wrap().query_wasm_smart(
            &self.pair_addr,
            &QueryMsg::SimulateProvide {
                assets: assets.to_vec(),
                slippage_tolerance: None,
            },
        )
    }

    pub fn provide_liquidity(
        &mut self,
        sender: &Addr,
        assets: &[Asset],
        min_lp_to_receive: Option<Uint128>,
    ) -> AnyResult<AppResponse> {
        let funds =
            assets.mock_coins_sent(&mut self.app, sender, &self.pair_addr, SendType::Allowance);

        let msg = ExecuteMsg::ProvideLiquidity {
            assets: assets.to_vec(),
            slippage_tolerance: None,
            auto_stake: None,
            receiver: None,
            min_lp_to_receive,
        };

        self.app
            .execute_contract(sender.clone(), self.pair_addr.clone(), &msg, &funds)
    }

    pub fn withdraw_liquidity(
        &mut self,
        sender: &Addr,
        amount: u128,
        assets: Vec<Asset>,
        min_assets_to_receive: Option<Vec<Asset>>,
    ) -> AnyResult<AppResponse> {
        self.app.execute_contract(
            sender.clone(),
            self.pair_addr.clone(),
            &ExecuteMsg::WithdrawLiquidity {
                assets,
                min_assets_to_receive,
            },
            &[coin(amount, self.lp_token.to_string())],
        )
    }

    pub fn swap(
        &mut self,
        sender: &Addr,
        offer_asset: &Asset,
        ask_asset_info: Option<AssetInfo>,
    ) -> AnyResult<AppResponse> {
        match &offer_asset.info {
            AssetInfo::Token { contract_addr } => {
                let msg = Cw20ExecuteMsg::Send {
                    contract: self.pair_addr.to_string(),
                    amount: offer_asset.amount,
                    msg: to_json_binary(&Cw20HookMsg::Swap {
                        ask_asset_info,
                        belief_price: None,
                        max_spread: None,
                        to: None,
                    })
                    .unwrap(),
                };

                self.app
                    .execute_contract(sender.clone(), contract_addr.clone(), &msg, &[])
            }
            AssetInfo::NativeToken { .. } => {
                let funds = offer_asset.mock_coin_sent(
                    &mut self.app,
                    sender,
                    &self.pair_addr,
                    SendType::None,
                );

                let msg = ExecuteMsg::Swap {
                    offer_asset: offer_asset.clone(),
                    ask_asset_info,
                    belief_price: None,
                    max_spread: None,
                    to: None,
                };

                self.app
                    .execute_contract(sender.clone(), self.pair_addr.clone(), &msg, &funds)
            }
        }
    }

    pub fn simulate_swap(
        &self,
        offer_asset: &Asset,
        ask_asset_info: Option<AssetInfo>,
    ) -> StdResult<SimulationResponse> {
        self.app.wrap().query_wasm_smart(
            &self.pair_addr,
            &QueryMsg::Simulation {
                offer_asset: offer_asset.clone(),
                ask_asset_info,
            },
        )
    }

    pub fn simulate_reverse_swap(
        &self,
        ask_asset: &Asset,
        offer_asset_info: Option<AssetInfo>,
    ) -> StdResult<ReverseSimulationResponse> {
        self.app.wrap().query_wasm_smart(
            &self.pair_addr,
            &QueryMsg::ReverseSimulation {
                ask_asset: ask_asset.clone(),
                offer_asset_info,
            },
        )
    }

    pub fn query_prices(&self) -> StdResult<CumulativePricesResponse> {
        self.app
            .wrap()
            .query_wasm_smart(&self.pair_addr, &QueryMsg::CumulativePrices {})
    }

    pub fn query_observe(&self, seconds_ago: u64) -> StdResult<OracleObservation> {
        self.app
            .wrap()
            .query_wasm_smart(&self.pair_addr, &QueryMsg::Observe { seconds_ago })
    }

    fn init_token(
        app: &mut TestApp,
        token_code: u64,
        name: String,
        decimals: u8,
        owner: &Addr,
    ) -> Addr {
        let init_balance = INIT_BALANCE * 10u128.pow(decimals as u32);
        app.instantiate_contract(
            token_code,
            owner.clone(),
            &astroport::token::InstantiateMsg {
                symbol: name.to_string(),
                name,
                decimals,
                initial_balances: vec![Cw20Coin {
                    address: owner.to_string(),
                    amount: Uint128::from(init_balance),
                }],
                mint: None,
                marketing: None,
            },
            &[],
            "{name}_token",
            None,
        )
        .unwrap()
    }

    pub fn token_balance(&self, token_addr: &Addr, user: &Addr) -> u128 {
        let resp: BalanceResponse = self
            .app
            .wrap()
            .query_wasm_smart(
                token_addr,
                &Cw20QueryMsg::Balance {
                    address: user.to_string(),
                },
            )
            .unwrap();

        resp.balance.u128()
    }

    pub fn native_balance(&self, denom: impl Into<String>, user: &Addr) -> u128 {
        self.app
            .wrap()
            .query_balance(user, denom)
            .unwrap()
            .amount
            .u128()
    }

    pub fn coin_balance(&self, coin: &TestCoin, user: &Addr) -> u128 {
        match &self.assets[coin] {
            AssetInfo::Token { contract_addr } => self.token_balance(contract_addr, user),
            AssetInfo::NativeToken { denom } => self.native_balance(denom, user),
        }
    }

    pub fn give_me_money(&mut self, assets: &[Asset], recipient: &Addr) {
        let funds =
            assets.mock_coins_sent(&mut self.app, &self.owner, recipient, SendType::Transfer);

        if !funds.is_empty() {
            self.app
                .send_tokens(self.owner.clone(), recipient.clone(), &funds)
                .unwrap();
        }
    }

    pub fn observe_price(&self, seconds_ago: u64) -> StdResult<Decimal> {
        self.app
            .wrap()
            .query_wasm_smart::<OracleObservation>(
                &self.pair_addr,
                &QueryMsg::Observe { seconds_ago },
            )
            .map(|val| val.price)
    }
}

#[derive(Clone, Copy)]
pub enum SendType {
    Allowance,
    Transfer,
    None,
}

pub trait AssetExt {
    fn mock_coin_sent(
        &self,
        app: &mut TestApp,
        user: &Addr,
        spender: &Addr,
        typ: SendType,
    ) -> Vec<Coin>;
}

impl AssetExt for Asset {
    fn mock_coin_sent(
        &self,
        app: &mut TestApp,
        user: &Addr,
        spender: &Addr,
        typ: SendType,
    ) -> Vec<Coin> {
        let mut funds = vec![];
        match &self.info {
            AssetInfo::Token { contract_addr } if !self.amount.is_zero() => {
                let msg = match typ {
                    SendType::Allowance => Cw20ExecuteMsg::IncreaseAllowance {
                        spender: spender.to_string(),
                        amount: self.amount,
                        expires: None,
                    },
                    SendType::Transfer => Cw20ExecuteMsg::Transfer {
                        recipient: spender.to_string(),
                        amount: self.amount,
                    },
                    _ => unimplemented!(),
                };
                app.execute_contract(user.clone(), contract_addr.clone(), &msg, &[])
                    .unwrap();
            }
            AssetInfo::NativeToken { denom } if !self.amount.is_zero() => {
                funds = vec![coin(self.amount.u128(), denom)];
            }
            _ => {}
        }

        funds
    }
}

pub trait AssetsExt {
    fn mock_coins_sent(
        &self,
        app: &mut TestApp,
        user: &Addr,
        spender: &Addr,
        typ: SendType,
    ) -> Vec<Coin>;
}

impl AssetsExt for &[Asset] {
    fn mock_coins_sent(
        &self,
        app: &mut TestApp,
        user: &Addr,
        spender: &Addr,
        typ: SendType,
    ) -> Vec<Coin> {
        let mut funds = vec![];
        for asset in self.iter() {
            funds.extend(asset.mock_coin_sent(app, user, spender, typ));
        }
        funds
    }
}

pub trait AppExtension {
    fn next_block(&mut self, time: u64);
}

impl AppExtension for TestApp {
    fn next_block(&mut self, time: u64) {
        self.update_block(|block| {
            block.time = block.time.plus_seconds(time);
            block.height += 1
        });
    }
}

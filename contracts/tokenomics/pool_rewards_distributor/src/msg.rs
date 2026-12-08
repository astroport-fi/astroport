use cosmwasm_schema::{cw_serde, QueryResponses};
use cosmwasm_std::{Addr, Decimal, Uint128};

/// A pool and its part of every distribution: `weight` over the sum of all weights.
#[cw_serde]
pub struct PoolWeight {
    /// The pool's LP token as Incentives knows it: a CW20 address or a tokenfactory denom
    pub lp_token: String,
    pub weight: u64,
}

#[cw_serde]
pub struct InstantiateMsg {
    /// Address allowed to change the pools and the Incentives contract
    pub owner: String,
    pub incentives: String,
    /// The native denom distributed, e.g. `uluna`
    pub reward_denom: String,
    pub pools: Vec<PoolWeight>,
    /// Share of a pool's LP supply that must be staked in Incentives before its rewards are
    /// scheduled, so a lone staker of a few units can't take a whole schedule. At most 1.
    pub min_lp_staked: Decimal,
}

#[cw_serde]
pub enum ExecuteMsg {
    /// Splits everything received since the last call across the pools by weight, then
    /// schedules each pool's part in Incentives over the coming epoch. Anyone can call it,
    /// with or without funds. A part that can't be scheduled yet stays owed to its pool: too
    /// small for Incentives' minimum, too little of the pool's LP staked, or rejected by
    /// Incentives.
    Distribute {},
    /// Owner only. Leaves unset fields as they are. A pool taken off the list loses what it
    /// was still owed to the next distribution.
    UpdateConfig {
        incentives: Option<String>,
        pools: Option<Vec<PoolWeight>>,
        min_lp_staked: Option<Decimal>,
    },
    ProposeNewOwner {
        owner: String,
        expires_in: u64,
    },
    DropOwnershipProposal {},
    ClaimOwnership {},
}

#[cw_serde]
#[derive(QueryResponses)]
pub enum QueryMsg {
    #[returns(Config)]
    Config {},
    /// What each pool is owed and not scheduled yet
    #[returns(Vec<PoolOwed>)]
    Owed {},
}

#[cw_serde]
pub struct Config {
    pub owner: Addr,
    pub incentives: Addr,
    pub reward_denom: String,
    pub pools: Vec<PoolWeight>,
    pub min_lp_staked: Decimal,
}

#[cw_serde]
pub struct PoolOwed {
    pub lp_token: String,
    pub amount: Uint128,
}

#[cw_serde]
pub struct MigrateMsg {}

use cosmwasm_schema::{cw_serde, QueryResponses};
use cosmwasm_std::{Addr, Decimal, Uint128};

use astroport::asset::{Asset, AssetInfo, PairInfo};
use astroport::pair::{
    ConfigResponse, PoolResponse, ReverseSimulationResponse, SimulationResponse,
};

/// Parameters the converter starts with. Given once, when an empty pair is migrated to it.
#[cw_serde]
pub struct InitParams {
    /// Address allowed to change the settings, unpause and move the denom admin
    pub owner: String,
    /// ASTRO bridged from Neutron (an IBC denom). The only asset accepted.
    pub old_astro_denom: String,
    /// The Terra tokenfactory ASTRO. The converter must be made its admin to mint it.
    pub new_astro_denom: String,
    /// Unix time in seconds after which nothing can be converted
    pub conversion_end: u64,
    /// Most new ASTRO this contract will ever mint. Bounds the damage if the bridge that
    /// issues the old ASTRO is ever compromised.
    pub max_convertible: Uint128,
    /// Addresses that can pause conversions, each on its own. They can't unpause.
    pub guardians: Vec<String>,
}

#[cw_serde]
pub struct MigrateMsg {
    /// Required when migrating from an Astroport pair
    pub init: Option<InitParams>,
}

#[cw_serde]
pub enum ExecuteMsg {
    /// The pair interface, so the router and the swap page convert like any other swap.
    /// The offer must be the old ASTRO; the same amount of new ASTRO goes to `to` or the sender.
    Swap {
        offer_asset: Asset,
        ask_asset_info: Option<AssetInfo>,
        belief_price: Option<Decimal>,
        max_spread: Option<Decimal>,
        to: Option<String>,
    },
    /// Converts the old ASTRO sent with the call into the same amount of new ASTRO
    Convert { receiver: Option<String> },
    /// Burns every new ASTRO this contract holds, including what is sent with the call.
    /// Anyone can call it.
    Burn {},
    /// Stops conversions at once. The owner or any guardian.
    Pause {},
    /// Resumes conversions. Owner only.
    Unpause {},
    /// Owner only
    UpdateConfig {
        conversion_end: Option<u64>,
        max_convertible: Option<Uint128>,
        add_guardians: Option<Vec<String>>,
        remove_guardians: Option<Vec<String>>,
    },
    /// Hands the new ASTRO's tokenfactory admin to another address; after that this contract
    /// can't mint anymore. Owner only.
    ChangeDenomAdmin { new_admin: String },
    /// Creates a request to change the owner. Valid for `expires_in` seconds.
    ProposeNewOwner { owner: String, expires_in: u64 },
    /// Removes the request to change the owner
    DropOwnershipProposal {},
    /// Claims ownership, by the proposed owner
    ClaimOwnership {},
}

#[cw_serde]
#[derive(QueryResponses)]
pub enum QueryMsg {
    #[returns(PairInfo)]
    Pair {},
    /// Always empty: the converter holds no liquidity
    #[returns(PoolResponse)]
    Pool {},
    #[returns(ConfigResponse)]
    Config {},
    #[returns(Vec<Asset>)]
    Share { amount: Uint128 },
    #[returns(SimulationResponse)]
    Simulation {
        offer_asset: Asset,
        ask_asset_info: Option<AssetInfo>,
    },
    #[returns(ReverseSimulationResponse)]
    ReverseSimulation {
        offer_asset_info: Option<AssetInfo>,
        ask_asset: Asset,
    },
    /// The converter's settings and running totals
    #[returns(ConverterResponse)]
    Converter {},
}

#[cw_serde]
pub struct ConverterResponse {
    pub owner: Addr,
    pub old_astro_denom: String,
    pub new_astro_denom: String,
    pub conversion_end: u64,
    pub max_convertible: Uint128,
    pub guardians: Vec<Addr>,
    pub paused: bool,
    /// New ASTRO minted so far, which is also the old ASTRO burned
    pub total_converted: Uint128,
    /// New ASTRO burned through `burn`
    pub total_burned: Uint128,
    /// What can still be converted right now: zero while paused or after the end
    pub convertible: Uint128,
}

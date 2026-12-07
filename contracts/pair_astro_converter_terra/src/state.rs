use cosmwasm_schema::cw_serde;
use cosmwasm_std::{Addr, Uint128};
use cw_storage_plus::Item;

use astroport::asset::PairInfo;
use astroport::common::OwnershipProposal;

#[cw_serde]
pub struct Config {
    /// Kept from the pair this contract was migrated from
    pub pair_info: PairInfo,
    pub factory_addr: Addr,
    pub owner: Addr,
    pub old_astro_denom: String,
    pub new_astro_denom: String,
    pub conversion_end: u64,
    pub max_convertible: Uint128,
    pub guardians: Vec<Addr>,
    pub paused: bool,
}

/// Same key as the pair's config, which it replaces
pub const CONFIG: Item<Config> = Item::new("config");
pub const TOTAL_CONVERTED: Item<Uint128> = Item::new("total_converted");
pub const TOTAL_BURNED: Item<Uint128> = Item::new("total_burned");
pub const OWNERSHIP_PROPOSAL: Item<OwnershipProposal> = Item::new("ownership_proposal");

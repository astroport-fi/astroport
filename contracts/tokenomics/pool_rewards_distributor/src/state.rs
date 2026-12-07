use cosmwasm_std::Uint128;
use cw_storage_plus::{Item, Map};

use astroport::common::OwnershipProposal;

use crate::msg::Config;

pub const CONFIG: Item<Config> = Item::new("config");
/// Rewards split to a pool and not yet scheduled in Incentives, by LP token
pub const OWED: Map<&str, Uint128> = Map::new("owed");
/// Schedules sent to Incentives, by reply id, so a rejected one goes back to its pool
pub const SENT: Map<u64, (String, Uint128)> = Map::new("sent");
pub const NEXT_REPLY_ID: Item<u64> = Item::new("next_reply_id");
pub const OWNERSHIP_PROPOSAL: Item<OwnershipProposal> = Item::new("ownership_proposal");

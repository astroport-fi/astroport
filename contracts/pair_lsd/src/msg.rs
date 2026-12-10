use cosmwasm_schema::cw_serde;
use cosmwasm_std::{Addr, Binary, Decimal, Decimal256};

use astroport::asset::AssetInfo;
use astroport::pair::FeeShareConfig;

#[cw_serde]
pub struct RateProviderParams {
    pub asset_info: AssetInfo,
    pub contract: String,
    pub query: Binary,
    pub max_daily_increase: Decimal,
    pub max_daily_decrease: Decimal,
}

#[cw_serde]
pub struct LsdPoolParams {
    pub amp: u64,
    pub owner: Option<String>,
    pub fee_bps: u16,
    pub rate_providers: Vec<RateProviderParams>,
}

#[cw_serde]
pub enum LsdPoolUpdateParams {
    StartChangingAmp {
        next_amp: u64,
        next_amp_time: u64,
    },
    StopChangingAmp {},
    EnableFeeShare {
        fee_share_bps: u16,
        fee_share_address: String,
    },
    DisableFeeShare,
    UpdateFee {
        fee_bps: u16,
    },
    SetRateProvider(RateProviderParams),
}

#[cw_serde]
pub struct RateProviderInfo {
    pub asset_info: AssetInfo,
    pub contract: Addr,
    pub query: Binary,
    pub max_daily_increase: Decimal,
    pub max_daily_decrease: Decimal,
    pub checkpoint_rate: Decimal256,
    pub checkpoint_time: u64,
    pub rate: Option<Decimal256>,
}

#[cw_serde]
pub struct LsdPoolConfig {
    pub amp: Decimal,
    pub fee_bps: u16,
    pub fee_share: Option<FeeShareConfig>,
    pub rate_providers: Vec<RateProviderInfo>,
}

use cosmwasm_std::{OverflowError, StdError, Uint128};
use cw_utils::PaymentError;
use thiserror::Error;

#[derive(Error, Debug, PartialEq)]
pub enum ContractError {
    #[error("{0}")]
    Std(#[from] StdError),

    #[error("{0}")]
    Payment(#[from] PaymentError),

    #[error("{0}")]
    Overflow(#[from] OverflowError),

    #[error("Unauthorized")]
    Unauthorized {},

    #[error(
        "This contract is created by migrating an empty Astroport pair, it cannot be instantiated"
    )]
    NotInstantiable {},

    #[error("Operation is not supported")]
    NotSupported {},

    #[error("Only {old} can be converted, into {new}")]
    AssetMismatch { old: String, new: String },

    #[error("Conversions are paused")]
    Paused {},

    #[error("Conversions closed at {end}")]
    Closed { end: u64 },

    #[error("Converting {amount} would exceed what is left to convert: {left}")]
    CapExceeded { amount: Uint128, left: Uint128 },

    #[error("The conversion end must be in the future")]
    EndInThePast {},

    #[error("The cap can't be below the {converted} already converted")]
    CapBelowConverted { converted: Uint128 },

    #[error("The pair must hold exactly the old and the new ASTRO denoms")]
    WrongPairAssets {},

    #[error("The pair has liquidity: {supply} LP tokens exist")]
    PairHasLiquidity { supply: Uint128 },

    #[error("Sent {sent} but the offer is {offer}")]
    AmountMismatch { sent: Uint128, offer: Uint128 },

    #[error(
        "A conversion returns exactly the amount offered, which is outside the price asked for"
    )]
    MaxSpreadAssertion {},

    #[error("Migration from {contract} {version} is not supported")]
    MigrationError { contract: String, version: String },
}

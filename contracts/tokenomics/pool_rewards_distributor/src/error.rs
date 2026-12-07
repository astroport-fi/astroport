use cosmwasm_std::{OverflowError, StdError};
use cw_utils::PaymentError;
use thiserror::Error;

use crate::contract::MAX_POOLS;

#[derive(Error, Debug, PartialEq)]
pub enum ContractError {
    #[error("{0}")]
    Std(#[from] StdError),

    #[error("{0}")]
    Overflow(#[from] OverflowError),

    #[error("{0}")]
    Payment(#[from] PaymentError),

    #[error("Unauthorized")]
    Unauthorized {},

    #[error("Only {denom} can be sent to the distributor")]
    UnexpectedFunds { denom: String },

    #[error("At most {MAX_POOLS} pools, each listed once with a weight above zero")]
    InvalidPools {},

    #[error("The minimum share of LP staked can't be above 1")]
    InvalidMinLpStaked {},

    #[error("A distribution is in progress")]
    InProgress {},

    #[error("Contract can't be migrated!")]
    MigrationError {},
}

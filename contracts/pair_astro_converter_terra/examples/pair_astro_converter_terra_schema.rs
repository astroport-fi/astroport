use cosmwasm_schema::write_api;
use cosmwasm_std::Empty;

use astroport_pair_converter_terra::msg::{ExecuteMsg, MigrateMsg, QueryMsg};

fn main() {
    write_api! {
        instantiate: Empty,
        query: QueryMsg,
        execute: ExecuteMsg,
        migrate: MigrateMsg,
    }
}

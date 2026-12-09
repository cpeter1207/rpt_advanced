//! Site acquisition outside station control and audio callbacks.

pub mod acquisition;
pub mod backends;
mod digital_bank;
pub mod iio;
pub mod radio;
pub mod worker;

pub(crate) mod command;

#[cfg(test)]
#[path = "equipment_fixture_tests.rs"]
mod equipment_fixture;

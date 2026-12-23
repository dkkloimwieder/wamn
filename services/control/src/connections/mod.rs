//! Connection and credential administration.

pub(crate) mod administration;
pub(crate) mod project;

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use tests::deactivation_live::{check_edge_refusals, command, command_error};

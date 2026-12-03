//! Check canonical quantities before sending them to PostgreSQL.

use wamn_guest::data_access::error::Error;

pub(super) fn validate<'a>(
    mut quantities: impl Iterator<Item = &'a str>,
    field: &str,
) -> Result<(), Error> {
    const MAX_WHOLE_DIGITS: usize = 131_072;
    const MAX_FRACTION_DIGITS: usize = 16_383;

    if quantities.all(|quantity| {
        let unsigned = quantity.strip_prefix('-').unwrap_or(quantity);
        let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        whole.len() <= MAX_WHOLE_DIGITS && fraction.len() <= MAX_FRACTION_DIGITS
    }) {
        Ok(())
    } else {
        Err(Error::invalid(field))
    }
}

#[cfg(test)]
mod tests {
    use super::validate;
    use wamn_guest::data_access::error::Error;

    #[test]
    fn canonical_quantities_must_fit_postgres() {
        let whole = "9".repeat(131_072);
        let fraction = "9".repeat(16_383);
        let at_limit = format!("-{whole}.{fraction}");
        let over_whole = format!("{whole}9.{fraction}");
        let over_fraction = format!("{whole}.{fraction}9");

        for field in ["value.line[].quantity", "value.line[].target_quantity"] {
            assert!(validate([at_limit.as_str(), &whole].into_iter(), field).is_ok());
            for too_long in [&over_whole, &over_fraction] {
                assert_eq!(
                    validate(["1", too_long.as_str()].into_iter(), field),
                    Err(Error::invalid(field))
                );
            }
        }
    }
}

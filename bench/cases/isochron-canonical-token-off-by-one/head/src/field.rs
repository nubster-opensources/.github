//! A field schedule: the set of matching values for one cron field, stored as a
//! bitset over the field's inclusive range.

use crate::error::CronError;

/// The set of matching values for one cron field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct FieldSchedule {
    mask: u64,
    min: u8,
    max: u8,
}

/// Static description of a cron field used to drive parsing and error
/// reporting.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FieldKind {
    /// The named field, for example "minute".
    pub name: &'static str,
    /// The lowest valid value.
    pub min: u8,
    /// The highest valid value.
    pub max: u8,
    /// The highest value accepted in expression syntax. Equals `max` unless the
    /// field admits cyclic aliases above its stored range, which wrap modulo
    /// `max + 1` (day-of-week: 7 is Sunday).
    pub accepted_max: u8,
    /// Optional name table; index 0 maps to `min`. For weekdays the table is
    /// `["SUN", "MON", ...]` with index 0 mapping to value 0.
    pub names: Option<&'static [&'static str]>,
}

pub(crate) const SECOND: FieldKind = FieldKind {
    name: "second",
    min: 0,
    max: 59,
    accepted_max: 59,
    names: None,
};
pub(crate) const MINUTE: FieldKind = FieldKind {
    name: "minute",
    min: 0,
    max: 59,
    accepted_max: 59,
    names: None,
};
pub(crate) const HOUR: FieldKind = FieldKind {
    name: "hour",
    min: 0,
    max: 23,
    accepted_max: 23,
    names: None,
};
pub(crate) const DAY_OF_MONTH: FieldKind = FieldKind {
    name: "day-of-month",
    min: 1,
    max: 31,
    accepted_max: 31,
    names: None,
};
pub(crate) const MONTH: FieldKind = FieldKind {
    name: "month",
    min: 1,
    max: 12,
    accepted_max: 12,
    names: Some(&[
        "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
    ]),
};
pub(crate) const DAY_OF_WEEK: FieldKind = FieldKind {
    name: "day-of-week",
    min: 0,
    max: 6,
    accepted_max: 7,
    names: Some(&["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"]),
};

impl FieldSchedule {
    /// Whether `value` is in the set. Values above 63 are never present.
    pub(crate) fn contains(self, value: u8) -> bool {
        value <= 63 && self.mask & (1u64 << value) != 0
    }

    /// The matching values in ascending order.
    pub(crate) fn values(self) -> Vec<u8> {
        (self.min..=self.max)
            .filter(|v| self.contains(*v))
            .collect()
    }

    /// Whether every value in the field range is present.
    pub(crate) fn is_full(self) -> bool {
        (self.min..=self.max).all(|v| self.contains(v))
    }

    /// Parse one cron field token into a `FieldSchedule`.
    ///
    /// # Errors
    ///
    /// Returns [`CronError::InvalidField`] or [`CronError::ValueOutOfRange`] if
    /// the token is malformed or references a value outside the field range.
    pub(crate) fn parse(token: &str, kind: FieldKind) -> Result<Self, CronError> {
        let mut mask = 0u64;
        for part in token.split(',') {
            mask |= parse_part(part, kind)?;
        }
        Ok(Self {
            mask,
            min: kind.min,
            max: kind.max,
        })
    }

    /// The canonical cron token for this set: `*` when the field is full,
    /// otherwise maximal ascending runs joined by commas. A run of one value is
    /// written bare, a run of two or more as `a-b`.
    ///
    /// The token is a function of the set, never of the source spelling, so two
    /// sets that are equal render identically.
    pub(crate) fn canonical_token(self) -> String {
        if self.is_full() {
            return "*".to_owned();
        }
        let values = self.values();
        let mut runs: Vec<String> = Vec::new();
        let mut index = 0;
        while index < values.len() {
            let start = values[index];
            let mut end = start;
            while index < values.len() && values[index + 1] == end + 1 {
                index += 1;
                end = values[index];
            }
            runs.push(if start == end {
                start.to_string()
            } else {
                format!("{start}-{end}")
            });
            index += 1;
        }
        runs.join(",")
    }
}

fn invalid(kind: FieldKind, token: &str, reason: &str) -> CronError {
    CronError::InvalidField {
        field: kind.name,
        token: token.to_owned(),
        reason: reason.to_owned(),
    }
}

fn parse_part(part: &str, kind: FieldKind) -> Result<u64, CronError> {
    if part.is_empty() {
        return Err(invalid(kind, part, "empty list entry"));
    }
    let (range_token, step) = match part.split_once('/') {
        Some((range_token, step_token)) => {
            if !is_canonical_decimal(step_token) {
                return Err(invalid(
                    kind,
                    part,
                    "step is not a canonical number (no leading sign or zero-padding)",
                ));
            }
            let step = step_token
                .parse::<u8>()
                .map_err(|_| invalid(kind, part, "step is not a number"))?;
            if step == 0 {
                return Err(invalid(kind, part, "step must be greater than zero"));
            }
            (range_token, Some(step))
        }
        None => (part, None),
    };

    let (start, end) = if range_token == "*" {
        (kind.min, kind.max)
    } else if let Some((low, high)) = range_token.split_once('-') {
        (
            resolve_value(low, kind, part)?,
            resolve_value(high, kind, part)?,
        )
    } else {
        let value = resolve_value(range_token, kind, part)?;
        match step {
            // A step from an alias above the stored range is rejected,
            // because `a/n` means `a-max/n` and an alias start has no
            // such range.
            Some(_) if value > kind.max => {
                let reason = format!(
                    "a step cannot start from the alias {value}; start from {} instead",
                    u32::from(value) % (u32::from(kind.max) + 1)
                );
                return Err(invalid(kind, part, &reason));
            }
            // `a/n` means `a-max/n`.
            Some(_) => (value, kind.max),
            None => (value, value),
        }
    };

    // For day-of-week, "5-7" has raw start=5, raw end=7 which is valid (5<=7).
    // For other fields, start > end is always an error.
    if start > end {
        return Err(invalid(kind, part, "range start is after range end"));
    }

    let step = step.unwrap_or(1);
    let mut mask = 0u64;
    let mut value = start;
    while value <= end {
        // Wrap modulo max + 1 so a cyclic alias above the stored range (day-of-week's
        // 7 for Sunday) folds onto its bit; for every other field accepted_max equals
        // max, so start..=end never reaches max + 1 and this is the identity.
        let bit = u32::from(value) % (u32::from(kind.max) + 1);
        mask |= 1u64 << bit;
        value = value.saturating_add(step);
    }
    Ok(mask)
}

fn resolve_value(raw: &str, kind: FieldKind, part: &str) -> Result<u8, CronError> {
    let value = if let Some(names) = kind.names {
        match names.iter().position(|name| name.eq_ignore_ascii_case(raw)) {
            Some(index) => kind.min.saturating_add(u8::try_from(index).unwrap_or(0)),
            None => parse_numeric(raw, kind, part)?,
        }
    } else {
        parse_numeric(raw, kind, part)?
    };

    if value < kind.min || value > kind.accepted_max {
        return Err(CronError::ValueOutOfRange {
            field: kind.name,
            value: u32::from(value),
            min: kind.min,
            max: kind.accepted_max,
        });
    }
    Ok(value)
}

/// Whether `raw` is a canonical non-negative decimal token: ASCII digits only,
/// no leading '+' sign, and no redundant leading zero. The single digit "0" is
/// canonical, but "00", "007" and "+5" are not. `u32`/`u8` parsing would accept
/// the latter silently, so both numeric paths gate on this first.
fn is_canonical_decimal(raw: &str) -> bool {
    !raw.is_empty()
        && raw.bytes().all(|byte| byte.is_ascii_digit())
        && (raw.len() == 1 || raw.as_bytes()[0] != b'0')
}

fn parse_numeric(raw: &str, kind: FieldKind, part: &str) -> Result<u8, CronError> {
    if !is_canonical_decimal(raw) {
        return Err(invalid(
            kind,
            part,
            "not a canonical number (no leading sign or zero-padding)",
        ));
    }
    // Parse as u32 first so out-of-range values produce ValueOutOfRange rather
    // than a generic parse error.
    let parsed = raw
        .parse::<u32>()
        .map_err(|_| invalid(kind, part, "not a number"))?;
    if parsed > u32::from(kind.accepted_max) {
        return Err(CronError::ValueOutOfRange {
            field: kind.name,
            value: parsed,
            min: kind.min,
            max: kind.accepted_max,
        });
    }
    // The check above guarantees parsed fits in u8; make that invariant
    // explicit rather than silently masking a conversion failure.
    u8::try_from(parsed).map_err(|_| CronError::ValueOutOfRange {
        field: kind.name,
        value: parsed,
        min: kind.min,
        max: kind.accepted_max,
    })
}

#[cfg(test)]
mod tests {
    use super::{DAY_OF_MONTH, DAY_OF_WEEK, FieldKind, FieldSchedule, HOUR, MINUTE, MONTH};

    fn token(spec: &str, kind: FieldKind) -> String {
        FieldSchedule::parse(spec, kind)
            .expect("valid")
            .canonical_token()
    }

    #[test]
    fn canonical_token_renders_a_full_field_as_a_star() {
        assert_eq!(token("*", MINUTE), "*");
        assert_eq!(token("0-59", MINUTE), "*");
        assert_eq!(token("1-31", DAY_OF_MONTH), "*");
        assert_eq!(token("1-12", MONTH), "*");
        assert_eq!(token("0-6", DAY_OF_WEEK), "*");
    }

    #[test]
    fn canonical_token_renders_a_single_value_bare() {
        assert_eq!(token("5", MINUTE), "5");
    }

    // A run of exactly two values is a range, not a two-entry list: one rule for
    // every run length means one spelling per set.
    #[test]
    fn canonical_token_renders_a_pair_as_a_range() {
        assert_eq!(token("5,6", MINUTE), "5-6");
    }

    #[test]
    fn canonical_token_renders_a_long_run_as_a_range() {
        assert_eq!(token("1-5", DAY_OF_WEEK), "1-5");
    }

    #[test]
    fn canonical_token_renders_isolated_values_as_a_list() {
        assert_eq!(token("0,15,30,45", MINUTE), "0,15,30,45");
    }

    #[test]
    fn canonical_token_mixes_runs_and_isolated_values_in_ascending_order() {
        assert_eq!(token("7,1-3", MINUTE), "1-3,7");
        assert_eq!(token("20,1-3,10-11", MINUTE), "1-3,10-11,20");
    }

    #[test]
    fn canonical_token_deduplicates_and_sorts_a_list() {
        assert_eq!(token("30,0,30,15", MINUTE), "0,15,30");
    }

    // A step is one spelling of a set among several, so it never survives.
    #[test]
    fn canonical_token_expands_a_step() {
        assert_eq!(token("*/15", MINUTE), "0,15,30,45");
        assert_eq!(token("0-6/2", HOUR), "0,2,4,6");
    }

    #[test]
    fn canonical_token_respects_a_non_zero_lower_bound() {
        assert_eq!(token("1", DAY_OF_MONTH), "1");
        assert_eq!(token("1-2", MONTH), "1-2");
        assert_eq!(token("1,3", MONTH), "1,3");
    }

    // The bitset only ever holds 0 for Sunday, the alias having been folded at
    // parse time, so the canonical token cannot spell it 7.
    #[test]
    fn canonical_token_folds_the_sunday_alias_onto_zero() {
        assert_eq!(token("7", DAY_OF_WEEK), "0");
        assert_eq!(token("5-7", DAY_OF_WEEK), "0,5-6");
    }

    #[test]
    fn canonical_token_renders_names_as_numbers() {
        assert_eq!(token("MON-FRI", DAY_OF_WEEK), "1-5");
        assert_eq!(token("JAN", MONTH), "1");
        assert_eq!(token("dec", MONTH), "12");
    }

    // The point of the whole design: the token depends on the set, never on how
    // the set was written.
    #[test]
    fn canonical_token_is_a_function_of_the_set_alone() {
        for (a, b, kind) in [
            ("MON-FRI", "1-5", DAY_OF_WEEK),
            ("7", "0", DAY_OF_WEEK),
            ("5-7", "0,5,6", DAY_OF_WEEK),
            ("*/15", "0,15,30,45", MINUTE),
            ("1,1,2", "1-2", MINUTE),
            ("3,2,1", "1-3", MINUTE),
            ("0-59", "*", MINUTE),
        ] {
            assert_eq!(
                token(a, kind),
                token(b, kind),
                "`{a}` and `{b}` name the same set"
            );
        }
    }
    use crate::error::CronError;

    // Issue #3: Vixie-semantics for day-of-week ranges containing 7
    #[test]
    fn weekday_range_five_to_seven_is_fri_sat_sun() {
        // "5-7" = Fri(5), Sat(6), Sun(0) - sorted ascending: [0, 5, 6]
        let field = FieldSchedule::parse("5-7", DAY_OF_WEEK).expect("valid");
        assert_eq!(field.values(), vec![0, 5, 6]);
    }

    #[test]
    fn weekday_range_zero_to_seven_is_all_days() {
        // "0-7" = all seven days
        let field = FieldSchedule::parse("0-7", DAY_OF_WEEK).expect("valid");
        assert_eq!(field.values(), vec![0, 1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn wildcard_fills_the_whole_range() {
        let field = FieldSchedule::parse("*", MINUTE).expect("valid");
        assert!(field.is_full());
        assert_eq!(field.values().len(), 60);
    }

    #[test]
    fn single_value_holds_only_that_value() {
        let field = FieldSchedule::parse("30", MINUTE).expect("valid");
        assert_eq!(field.values(), vec![30]);
    }

    #[test]
    fn range_is_inclusive() {
        let field = FieldSchedule::parse("9-11", HOUR).expect("valid");
        assert_eq!(field.values(), vec![9, 10, 11]);
    }

    #[test]
    fn step_over_wildcard() {
        let field = FieldSchedule::parse("*/15", MINUTE).expect("valid");
        assert_eq!(field.values(), vec![0, 15, 30, 45]);
    }

    #[test]
    fn step_over_range() {
        let field = FieldSchedule::parse("0-10/5", MINUTE).expect("valid");
        assert_eq!(field.values(), vec![0, 5, 10]);
    }

    #[test]
    fn value_slash_step_runs_to_max() {
        let field = FieldSchedule::parse("5/10", HOUR).expect("valid");
        assert_eq!(field.values(), vec![5, 15]);
    }

    #[test]
    fn comma_list_unions_entries() {
        let field = FieldSchedule::parse("1,15,30", MINUTE).expect("valid");
        assert_eq!(field.values(), vec![1, 15, 30]);
    }

    #[test]
    fn month_names_are_case_insensitive() {
        let field = FieldSchedule::parse("jan-mar", MONTH).expect("valid");
        assert_eq!(field.values(), vec![1, 2, 3]);
    }

    #[test]
    fn weekday_seven_is_sunday() {
        let field = FieldSchedule::parse("7", DAY_OF_WEEK).expect("valid");
        assert_eq!(field.values(), vec![0]);
    }

    #[test]
    fn weekday_names_resolve() {
        let field = FieldSchedule::parse("MON,FRI", DAY_OF_WEEK).expect("valid");
        assert_eq!(field.values(), vec![1, 5]);
    }

    #[test]
    fn out_of_range_value_is_reported() {
        let error = FieldSchedule::parse("99", MINUTE).unwrap_err();
        assert!(matches!(
            error,
            CronError::ValueOutOfRange {
                field: "minute",
                value: 99,
                ..
            }
        ));
    }

    #[test]
    fn zero_step_is_rejected() {
        let error = FieldSchedule::parse("*/0", MINUTE).unwrap_err();
        assert!(matches!(
            error,
            CronError::InvalidField {
                field: "minute",
                ..
            }
        ));
    }

    #[test]
    fn reversed_range_is_rejected() {
        let error = FieldSchedule::parse("10-5", HOUR).unwrap_err();
        assert!(matches!(
            error,
            CronError::InvalidField { field: "hour", .. }
        ));
    }

    // Issue #23: standard Vixie cron accepts only plain decimal digits. A
    // leading '+' sign or redundant leading zeros are non-canonical and must
    // be rejected, while the single digit "0" stays valid.
    #[test]
    fn leading_plus_numeric_is_rejected() {
        let error = FieldSchedule::parse("+5", MINUTE).unwrap_err();
        assert!(matches!(
            error,
            CronError::InvalidField {
                field: "minute",
                ..
            }
        ));
    }

    #[test]
    fn zero_padded_numeric_is_rejected() {
        for token in ["007", "00"] {
            let error = FieldSchedule::parse(token, MINUTE).unwrap_err();
            assert!(matches!(
                error,
                CronError::InvalidField {
                    field: "minute",
                    ..
                }
            ));
        }
    }

    #[test]
    fn bare_zero_stays_valid() {
        let field = FieldSchedule::parse("0", MINUTE).expect("valid");
        assert_eq!(field.values(), vec![0]);
    }

    #[test]
    fn weekday_non_canonical_numeric_is_rejected() {
        for token in ["007", "+0"] {
            let error = FieldSchedule::parse(token, DAY_OF_WEEK).unwrap_err();
            assert!(matches!(
                error,
                CronError::InvalidField {
                    field: "day-of-week",
                    ..
                }
            ));
        }
    }

    #[test]
    fn weekday_bare_zero_is_sunday() {
        let field = FieldSchedule::parse("0", DAY_OF_WEEK).expect("valid");
        assert_eq!(field.values(), vec![0]);
    }

    // Issue #27: the step token of `/N` must follow the same canonical rule as
    // values; a leading '+' or zero-padding is rejected.
    #[test]
    fn non_canonical_step_is_rejected() {
        for token in ["*/+5", "*/007", "*/05"] {
            let error = FieldSchedule::parse(token, MINUTE).unwrap_err();
            assert!(matches!(
                error,
                CronError::InvalidField {
                    field: "minute",
                    ..
                }
            ));
        }
    }

    #[test]
    fn canonical_step_stays_valid() {
        let field = FieldSchedule::parse("*/20", MINUTE).expect("valid");
        assert_eq!(field.values(), vec![0, 20, 40]);
    }

    #[test]
    fn zero_step_still_reports_zero_error() {
        let error = FieldSchedule::parse("*/0", MINUTE).unwrap_err();
        assert!(matches!(
            error,
            CronError::InvalidField { field: "minute", reason, .. } if reason.contains("greater than zero")
        ));
    }

    #[test]
    fn non_canonical_error_message_mentions_canonical() {
        for token in ["+5", "*/+5"] {
            let error = FieldSchedule::parse(token, MINUTE).unwrap_err();
            assert!(matches!(
                error,
                CronError::InvalidField { reason, .. } if reason.contains("canonical")
            ));
        }
    }

    // Issue #44: day-of-week accepts 0..=7 (7 is the Sunday alias), so the
    // out-of-range error must report an accepted max of 7, not 6.
    #[test]
    fn day_of_week_out_of_range_error_reports_accepted_max() {
        let error = FieldSchedule::parse("8", DAY_OF_WEEK).unwrap_err();
        assert_eq!(
            error,
            CronError::ValueOutOfRange {
                field: "day-of-week",
                value: 8,
                min: 0,
                max: 7,
            }
        );
        assert_eq!(
            error.to_string(),
            "day-of-week value 8 is out of range 0..=7"
        );
    }

    #[test]
    fn day_of_week_range_beyond_alias_is_rejected() {
        let error = FieldSchedule::parse("0-8", DAY_OF_WEEK).unwrap_err();
        assert!(matches!(
            error,
            CronError::ValueOutOfRange {
                field: "day-of-week",
                value: 8,
                max: 7,
                ..
            }
        ));
    }

    #[test]
    fn day_of_week_accepts_zero_six_seven_and_alias_range() {
        assert_eq!(
            FieldSchedule::parse("0", DAY_OF_WEEK)
                .expect("valid")
                .values(),
            vec![0]
        );
        assert_eq!(
            FieldSchedule::parse("6", DAY_OF_WEEK)
                .expect("valid")
                .values(),
            vec![6]
        );
        assert_eq!(
            FieldSchedule::parse("7", DAY_OF_WEEK)
                .expect("valid")
                .values(),
            vec![0]
        );
        assert_eq!(
            FieldSchedule::parse("5-7", DAY_OF_WEEK)
                .expect("valid")
                .values(),
            vec![0, 5, 6]
        );
    }

    // Issue #63: a step cannot start from the alias 7 (Sunday). The bare form
    // `a/n` expands to `a-max/n`, and 7 is above the stored max of 6, so the
    // rejection must say so explicitly instead of reporting a range error.
    #[test]
    fn day_of_week_step_from_sunday_alias_is_rejected() {
        let error = FieldSchedule::parse("7/2", DAY_OF_WEEK).unwrap_err();
        assert_eq!(
            error,
            CronError::InvalidField {
                field: "day-of-week",
                token: "7/2".to_owned(),
                reason: "a step cannot start from the alias 7; start from 0 instead".to_owned(),
            }
        );
        assert_eq!(
            error.to_string(),
            "invalid day-of-week field, token \"7/2\": a step cannot start from the alias 7; start from 0 instead"
        );
        assert!(
            !matches!(&error, CronError::InvalidField { reason, .. } if reason.contains("range"))
        );

        let error = FieldSchedule::parse("7/1", DAY_OF_WEEK).unwrap_err();
        assert_eq!(
            error,
            CronError::InvalidField {
                field: "day-of-week",
                token: "7/1".to_owned(),
                reason: "a step cannot start from the alias 7; start from 0 instead".to_owned(),
            }
        );
        assert_eq!(
            error.to_string(),
            "invalid day-of-week field, token \"7/1\": a step cannot start from the alias 7; start from 0 instead"
        );
    }

    #[test]
    fn day_of_week_bare_start_step_keeps_meaning() {
        assert_eq!(
            FieldSchedule::parse("0/2", DAY_OF_WEEK)
                .expect("valid")
                .values(),
            vec![0, 2, 4, 6]
        );
        assert_eq!(
            FieldSchedule::parse("SUN/2", DAY_OF_WEEK)
                .expect("valid")
                .values(),
            vec![0, 2, 4, 6]
        );
        assert_eq!(
            FieldSchedule::parse("1/2", DAY_OF_WEEK)
                .expect("valid")
                .values(),
            vec![1, 3, 5]
        );
        assert_eq!(
            FieldSchedule::parse("6/1", DAY_OF_WEEK)
                .expect("valid")
                .values(),
            vec![6]
        );
    }

    #[test]
    fn day_of_week_explicit_alias_range_with_step_is_accepted() {
        assert_eq!(
            FieldSchedule::parse("7-7/2", DAY_OF_WEEK)
                .expect("valid")
                .values(),
            vec![0]
        );
        assert_eq!(
            FieldSchedule::parse("5-7/2", DAY_OF_WEEK)
                .expect("valid")
                .values(),
            vec![0, 5]
        );
    }

    #[test]
    fn minute_out_of_range_error_keeps_field_max() {
        let error = FieldSchedule::parse("60", MINUTE).unwrap_err();
        assert_eq!(
            error,
            CronError::ValueOutOfRange {
                field: "minute",
                value: 60,
                min: 0,
                max: 59,
            }
        );
        assert_eq!(error.to_string(), "minute value 60 is out of range 0..=59");
    }
}

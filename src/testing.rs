//! Deterministic test helpers and conventions for ee (EE-013, EE-TST-002).
//!
//! This module provides test utilities, conventions, and builders for writing
//! consistent, deterministic unit tests across ee crates.
//!
//! # Test Conventions (EE-TST-002)
//!
//! ## Required Test Categories
//!
//! Every module should include inline `#[cfg(test)]` tests covering:
//! 1. **Happy path**: normal successful operation
//! 2. **Boundary inputs**: empty collections, zero values, max values
//! 3. **Invalid inputs**: malformed data, out-of-range values
//! 4. **Degraded state**: missing dependencies, stale indexes
//! 5. **Idempotency**: repeated calls produce consistent results
//! 6. **Mutation guards**: read-only operations don't mutate
//!
//! ## Prohibited Test Dependencies
//!
//! Tests must NOT depend on:
//! - Network access (use mock adapters)
//! - Wall-clock time (use TEST_TIMESTAMP or LabRuntime virtual time)
//! - Ambient user config (~/.ee, environment variables)
//! - Hidden global state (static mutable, process-wide singletons)
//! - Filesystem outside tempdir (use tempfile::tempdir)
//!
//! ## Standard Test Pattern
//!
//! ```ignore
//! #[cfg(test)]
//! mod tests {
//!     use super::*;
//!
//!     type TestResult = Result<(), String>;
//!
//!     fn ensure<T: std::fmt::Debug + PartialEq>(
//!         actual: T, expected: T, ctx: &str
//!     ) -> TestResult {
//!         if actual == expected { Ok(()) }
//!         else { Err(format!("{ctx}: expected {expected:?}, got {actual:?}")) }
//!     }
//!
//!     #[test]
//!     fn my_function_happy_path() -> TestResult {
//!         let result = my_function(valid_input());
//!         ensure(result.is_ok(), true, "succeeds with valid input")
//!     }
//!
//!     #[test]
//!     fn my_function_empty_input() -> TestResult {
//!         let result = my_function(&[]);
//!         ensure(result, expected_empty_result(), "handles empty input")
//!     }
//! }
//! ```
//!
//! # Features
//!
//! - Deterministic scheduling: same seed produces identical execution order
//! - Virtual time: no wall-clock dependencies in tests
//! - Fixed test fixtures: canonical timestamps, IDs, and seeds
//! - Assertion helpers: ensure, ensure_equal, ensure_contains, etc.
//! - Test builders: workspace, memory, capability fixtures
//!
//! # Usage
//!
//! ```ignore
//! use ee::testing::{lab_runtime, TEST_SEED, TEST_TIMESTAMP, TestResult};
//!
//! #[test]
//! fn async_test_is_deterministic() -> TestResult {
//!     let mut runtime = lab_runtime(TEST_SEED);
//!     // ... test async logic with deterministic scheduling ...
//!     Ok(())
//! }
//! ```

use std::cmp::Ordering;

use asupersync::lab::{LabConfig, LabRuntime};
use regex_lite::Regex;
use serde_json::Value;

/// Default seed for deterministic tests.
///
/// Using the same seed ensures identical scheduling across test runs.
/// Choose a different seed only when testing randomness-dependent behavior.
pub const TEST_SEED: u64 = 42;

/// Secondary seed for tests that need two independent runtimes.
pub const TEST_SEED_ALT: u64 = 7;

/// Canonical timestamp for test fixtures (RFC 3339).
///
/// Using a fixed timestamp ensures deterministic ID generation and
/// time-based ordering in tests.
pub const TEST_TIMESTAMP: &str = "2026-01-01T00:00:00Z";

/// Canonical workspace ID for test fixtures (30 chars).
pub const TEST_WORKSPACE_ID: &str = "wsp_test0000000000000000000000";

/// Canonical memory ID for test fixtures (30 chars).
pub const TEST_MEMORY_ID: &str = "mem_test0000000000000000000000";

/// Canonical audit ID for test fixtures (32 chars).
pub const TEST_AUDIT_ID: &str = "audit_test0000000000000000000000";

/// Canonical pack ID for test fixtures (31 chars).
pub const TEST_PACK_ID: &str = "pack_test0000000000000000000000";

/// Canonical hash for test fixtures (64 hex chars).
pub const TEST_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// Canonical degradation code for test fixtures.
pub const TEST_DEGRADATION_CODE: &str = "test_degraded";

// ============================================================================
// Test Result Type and Assertion Helpers (EE-TST-002)
// ============================================================================

/// Standard test result type for ee unit tests.
///
/// Using `Result<(), String>` allows tests to use `?` for early returns
/// and provides descriptive error messages on failure.
pub type TestResult = Result<(), String>;

/// Validate a JSON value against the bounded Draft 2020-12 keyword subset used
/// by ee's checked-in public schemas.
///
/// This intentionally rejects unsupported external references and supports the
/// scalar, object, collection, composition, local-reference, and RFC 3339
/// constraints exercised by the repository's contract schemas.
pub fn validate_json_schema_instance(value: &Value, schema: &Value) -> TestResult {
    validate_json_schema_value(value, schema, schema, "$")
}

fn validate_json_schema_value(
    value: &Value,
    schema: &Value,
    root_schema: &Value,
    path: &str,
) -> TestResult {
    if let Value::Bool(accepts) = schema {
        return if *accepts {
            Ok(())
        } else {
            Err(format!("{path} is forbidden by the schema"))
        };
    }
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        let pointer = reference
            .strip_prefix('#')
            .ok_or_else(|| format!("unsupported non-local $ref {reference}"))?;
        let target = root_schema
            .pointer(pointer)
            .ok_or_else(|| format!("unresolved $ref {reference}"))?;
        return validate_json_schema_value(value, target, root_schema, path);
    }

    if let Some(options) = schema.get("oneOf").and_then(Value::as_array) {
        let matches = options
            .iter()
            .filter(|candidate| {
                validate_json_schema_value(value, candidate, root_schema, path).is_ok()
            })
            .count();
        if matches != 1 {
            return Err(format!(
                "{path} matched {matches} oneOf branches instead of exactly one"
            ));
        }
    }
    if let Some(options) = schema.get("anyOf").and_then(Value::as_array)
        && !options.iter().any(|candidate| {
            validate_json_schema_value(value, candidate, root_schema, path).is_ok()
        })
    {
        return Err(format!("{path} did not match any anyOf branch"));
    }
    if let Some(all_of) = schema.get("allOf").and_then(Value::as_array) {
        for candidate in all_of {
            validate_json_schema_value(value, candidate, root_schema, path)?;
        }
    }
    if let Some(denied) = schema.get("not") {
        let matches = match denied {
            Value::Bool(accepts) => *accepts,
            _ => validate_json_schema_value(value, denied, root_schema, path).is_ok(),
        };
        if matches {
            return Err(format!("{path} matched a forbidden schema branch"));
        }
    }

    if let Some(expected) = schema.get("const")
        && !json_schema_values_equal(value, expected)
    {
        return Err(format!("{path} expected const {expected}, got {value}"));
    }
    if let Some(enum_values) = schema.get("enum").and_then(Value::as_array)
        && !enum_values
            .iter()
            .any(|candidate| json_schema_values_equal(candidate, value))
    {
        return Err(format!(
            "{path} value {value} is not in enum {enum_values:?}"
        ));
    }

    if let Some(expected_types) = json_schema_types(schema)
        && !expected_types
            .iter()
            .any(|expected_type| json_schema_type_matches(value, expected_type))
    {
        return Err(format!(
            "{path} expected type {expected_types:?}, got {}",
            json_schema_type_name(value)
        ));
    }

    if let Some(string) = value.as_str() {
        let length = string.chars().count();
        if let Some(min_length) = schema.get("minLength").and_then(Value::as_u64)
            && length < min_length as usize
        {
            return Err(format!("{path} has fewer than {min_length} characters"));
        }
        if let Some(max_length) = schema.get("maxLength").and_then(Value::as_u64)
            && length > max_length as usize
        {
            return Err(format!("{path} has more than {max_length} characters"));
        }
        if let Some(pattern) = schema.get("pattern").and_then(Value::as_str) {
            let regex = Regex::new(pattern).map_err(|error| {
                format!("{path} schema has invalid pattern {pattern:?}: {error}")
            })?;
            if !regex.is_match(string) {
                return Err(format!(
                    "{path} value {string:?} does not match {pattern:?}"
                ));
            }
        }
        if schema.get("format").and_then(Value::as_str) == Some("date-time")
            && chrono::DateTime::parse_from_rfc3339(string).is_err()
        {
            return Err(format!(
                "{path} value {string:?} is not an RFC 3339 date-time"
            ));
        }
    }

    if let Some(number) = value.as_number() {
        if let Some(minimum) = schema.get("minimum").and_then(Value::as_number) {
            let ordering = compare_json_numbers(number, minimum).ok_or_else(|| {
                format!("{path} could not compare value {number} with minimum {minimum}")
            })?;
            if ordering == Ordering::Less {
                return Err(format!("{path} value {number} is below minimum {minimum}"));
            }
        }
        if let Some(maximum) = schema.get("maximum").and_then(Value::as_number) {
            let ordering = compare_json_numbers(number, maximum).ok_or_else(|| {
                format!("{path} could not compare value {number} with maximum {maximum}")
            })?;
            if ordering == Ordering::Greater {
                return Err(format!("{path} value {number} is above maximum {maximum}"));
            }
        }
        if let Some(minimum) = schema.get("exclusiveMinimum").and_then(Value::as_number) {
            let ordering = compare_json_numbers(number, minimum).ok_or_else(|| {
                format!("{path} could not compare value {number} with exclusive minimum {minimum}")
            })?;
            if ordering.is_le() {
                return Err(format!(
                    "{path} value {number} is not above exclusive minimum {minimum}"
                ));
            }
        }
        if let Some(maximum) = schema.get("exclusiveMaximum").and_then(Value::as_number) {
            let ordering = compare_json_numbers(number, maximum).ok_or_else(|| {
                format!("{path} could not compare value {number} with exclusive maximum {maximum}")
            })?;
            if ordering.is_ge() {
                return Err(format!(
                    "{path} value {number} is not below exclusive maximum {maximum}"
                ));
            }
        }
    }

    if let Some(object) = value.as_object() {
        if let Some(min_properties) = schema.get("minProperties").and_then(Value::as_u64)
            && object.len() < min_properties as usize
        {
            return Err(format!("{path} has fewer than {min_properties} properties"));
        }
        if let Some(max_properties) = schema.get("maxProperties").and_then(Value::as_u64)
            && object.len() > max_properties as usize
        {
            return Err(format!("{path} has more than {max_properties} properties"));
        }
        if let Some(required) = schema.get("required").and_then(Value::as_array) {
            for field in required {
                let field = field
                    .as_str()
                    .ok_or_else(|| format!("{path} schema required entry is not a string"))?;
                if !object.contains_key(field) {
                    return Err(format!("{path} missing required field {field}"));
                }
            }
        }

        let properties = schema.get("properties").and_then(Value::as_object);
        for (key, child) in object {
            let child_path = format!("{path}.{key}");
            if let Some(property_schema) = properties.and_then(|entries| entries.get(key)) {
                validate_json_schema_value(child, property_schema, root_schema, &child_path)?;
                continue;
            }
            match schema.get("additionalProperties") {
                Some(Value::Bool(false)) => {
                    return Err(format!("{path} contains unexpected field {key}"));
                }
                Some(Value::Object(property_schema)) => validate_json_schema_value(
                    child,
                    &Value::Object(property_schema.clone()),
                    root_schema,
                    &child_path,
                )?,
                Some(Value::Bool(true)) | None => {}
                Some(other) => {
                    return Err(format!(
                        "{path} has unsupported additionalProperties schema {other}"
                    ));
                }
            }
        }
    }

    if let Some(array) = value.as_array() {
        if let Some(contains) = schema.get("contains") {
            let matches = array
                .iter()
                .filter(|item| match contains {
                    Value::Bool(accepts) => *accepts,
                    _ => validate_json_schema_value(item, contains, root_schema, path).is_ok(),
                })
                .count();
            let matches = u64::try_from(matches).unwrap_or(u64::MAX);
            let minimum = schema
                .get("minContains")
                .map(|minimum| {
                    minimum
                        .as_u64()
                        .ok_or_else(|| format!("{path} minContains must be a non-negative integer"))
                })
                .transpose()?
                .unwrap_or(1);
            let maximum = schema
                .get("maxContains")
                .map(|maximum| {
                    maximum
                        .as_u64()
                        .ok_or_else(|| format!("{path} maxContains must be a non-negative integer"))
                })
                .transpose()?;
            if matches < minimum || maximum.is_some_and(|maximum| matches > maximum) {
                return Err(format!(
                    "{path} has {matches} matching contains items; expected at least {minimum} and at most {maximum:?}"
                ));
            }
        }
        if let Some(min_items) = schema.get("minItems").and_then(Value::as_u64)
            && array.len() < min_items as usize
        {
            return Err(format!("{path} has fewer than {min_items} items"));
        }
        if let Some(max_items) = schema.get("maxItems").and_then(Value::as_u64)
            && array.len() > max_items as usize
        {
            return Err(format!("{path} has more than {max_items} items"));
        }
        if schema.get("uniqueItems").and_then(Value::as_bool) == Some(true) {
            for (index, item) in array.iter().enumerate() {
                if array[..index]
                    .iter()
                    .any(|existing| json_schema_values_equal(existing, item))
                {
                    return Err(format!("{path}[{index}] duplicates an earlier item"));
                }
            }
        }
        if let Some(prefix_items) = schema.get("prefixItems").and_then(Value::as_array) {
            for (index, item_schema) in prefix_items.iter().enumerate() {
                if let Some(item) = array.get(index) {
                    validate_json_schema_value(
                        item,
                        item_schema,
                        root_schema,
                        &format!("{path}[{index}]"),
                    )?;
                }
            }
        }
        if let Some(item_schema) = schema.get("items") {
            for (index, item) in array.iter().enumerate() {
                validate_json_schema_value(
                    item,
                    item_schema,
                    root_schema,
                    &format!("{path}[{index}]"),
                )?;
            }
        }
    }

    Ok(())
}

fn json_schema_types(schema: &Value) -> Option<Vec<&str>> {
    match schema.get("type")? {
        Value::String(single) => Some(vec![single.as_str()]),
        Value::Array(values) => Some(values.iter().filter_map(Value::as_str).collect()),
        _ => None,
    }
}

fn json_schema_type_matches(value: &Value, expected: &str) -> bool {
    match expected {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "number" => value.is_number(),
        "integer" => value.as_number().is_some_and(json_schema_number_is_integer),
        "string" => value.is_string(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        _ => false,
    }
}

fn json_schema_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(number) if json_schema_number_is_integer(number) => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[derive(Debug)]
struct NormalizedJsonDecimal {
    negative: bool,
    digits: Vec<u8>,
    exponent: SignedDecimalInteger,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SignedDecimalInteger {
    negative: bool,
    digits: Vec<u8>,
}

impl SignedDecimalInteger {
    fn zero() -> Self {
        Self {
            negative: false,
            digits: vec![0],
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        let negative = raw.starts_with('-');
        let digits = raw
            .strip_prefix('-')
            .or_else(|| raw.strip_prefix('+'))
            .unwrap_or(raw);
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let digits = digits
            .bytes()
            .skip_while(|digit| *digit == b'0')
            .map(|digit| digit - b'0')
            .collect::<Vec<_>>();
        if digits.is_empty() {
            return Some(Self::zero());
        }
        Some(Self { negative, digits })
    }

    fn from_usize(value: usize) -> Self {
        Self {
            negative: false,
            digits: value
                .to_string()
                .bytes()
                .map(|digit| digit - b'0')
                .collect(),
        }
    }

    fn is_zero(&self) -> bool {
        self.digits == [0]
    }

    fn is_nonnegative(&self) -> bool {
        !self.negative
    }

    fn compare_absolute(left: &[u8], right: &[u8]) -> Ordering {
        left.len().cmp(&right.len()).then_with(|| left.cmp(right))
    }

    fn add_absolute(left: &[u8], right: &[u8]) -> Vec<u8> {
        let mut output = Vec::with_capacity(left.len().max(right.len()) + 1);
        let mut left_index = left.len();
        let mut right_index = right.len();
        let mut carry = 0_u8;
        while left_index > 0 || right_index > 0 || carry != 0 {
            let left_digit = if left_index > 0 {
                left_index -= 1;
                left[left_index]
            } else {
                0
            };
            let right_digit = if right_index > 0 {
                right_index -= 1;
                right[right_index]
            } else {
                0
            };
            let sum = left_digit + right_digit + carry;
            output.push(sum % 10);
            carry = sum / 10;
        }
        output.reverse();
        output
    }

    fn subtract_absolute(larger: &[u8], smaller: &[u8]) -> Vec<u8> {
        debug_assert!(Self::compare_absolute(larger, smaller) != Ordering::Less);
        let mut output = Vec::with_capacity(larger.len());
        let mut smaller_index = smaller.len();
        let mut borrow = 0_i8;
        for larger_digit in larger.iter().rev() {
            let smaller_digit = if smaller_index > 0 {
                smaller_index -= 1;
                smaller[smaller_index] as i8
            } else {
                0
            };
            let mut difference = *larger_digit as i8 - borrow - smaller_digit;
            if difference < 0 {
                difference += 10;
                borrow = 1;
            } else {
                borrow = 0;
            }
            output.push(difference as u8);
        }
        debug_assert_eq!(borrow, 0);
        output.reverse();
        let first_nonzero = output
            .iter()
            .position(|digit| *digit != 0)
            .unwrap_or(output.len() - 1);
        output[first_nonzero..].to_vec()
    }

    fn add_signed_usize(&mut self, negative: bool, value: usize) {
        if value == 0 {
            return;
        }
        let other = Self::from_usize(value);
        if self.is_zero() {
            self.negative = negative;
            self.digits = other.digits;
            return;
        }
        if self.negative == negative {
            self.digits = Self::add_absolute(&self.digits, &other.digits);
            return;
        }
        match Self::compare_absolute(&self.digits, &other.digits) {
            Ordering::Greater => {
                self.digits = Self::subtract_absolute(&self.digits, &other.digits);
            }
            Ordering::Equal => *self = Self::zero(),
            Ordering::Less => {
                self.digits = Self::subtract_absolute(&other.digits, &self.digits);
                self.negative = negative;
            }
        }
    }

    fn add_usize(&mut self, value: usize) {
        self.add_signed_usize(false, value);
    }

    fn subtract_usize(&mut self, value: usize) {
        self.add_signed_usize(true, value);
    }

    fn compare(&self, other: &Self) -> Ordering {
        if self.negative != other.negative {
            return if self.negative {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        let ordering = Self::compare_absolute(&self.digits, &other.digits);
        if self.negative {
            ordering.reverse()
        } else {
            ordering
        }
    }
}

// Compare the decimal rendering exactly so a u64::MAX schema boundary is not
// rounded to 2^64 through f64 before applying minimum/maximum keywords.
fn normalize_json_number(number: &serde_json::Number) -> Option<NormalizedJsonDecimal> {
    let rendered = number.to_string();
    let (mantissa, explicit_exponent) = rendered.find(['e', 'E']).map_or(
        Some((rendered.as_str(), SignedDecimalInteger::zero())),
        |index| {
            SignedDecimalInteger::parse(&rendered[index + 1..])
                .map(|exponent| (&rendered[..index], exponent))
        },
    )?;
    if mantissa.is_empty() {
        return None;
    }
    let (negative, mantissa) = mantissa
        .strip_prefix('-')
        .map_or((false, mantissa), |unsigned| (true, unsigned));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if whole.is_empty()
        || !whole.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let mut digits = whole
        .bytes()
        .chain(fraction.bytes())
        .skip_while(|byte| *byte == b'0')
        .collect::<Vec<_>>();
    if digits.is_empty() {
        return Some(NormalizedJsonDecimal {
            negative: false,
            digits: vec![b'0'],
            exponent: SignedDecimalInteger::zero(),
        });
    }
    let mut exponent = explicit_exponent;
    exponent.subtract_usize(fraction.len());
    while digits.last() == Some(&b'0') {
        digits.pop();
        exponent.add_usize(1);
    }
    Some(NormalizedJsonDecimal {
        negative,
        digits,
        exponent,
    })
}

fn json_schema_number_is_integer(number: &serde_json::Number) -> bool {
    normalize_json_number(number).is_some_and(|number| number.exponent.is_nonnegative())
}

fn json_schema_values_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => {
            compare_json_numbers(left, right) == Some(Ordering::Equal)
        }
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(left, right)| json_schema_values_equal(left, right))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left.iter().all(|(key, left)| {
                    right
                        .get(key)
                        .is_some_and(|right| json_schema_values_equal(left, right))
                })
        }
        _ => left == right,
    }
}

fn compare_json_numbers(left: &serde_json::Number, right: &serde_json::Number) -> Option<Ordering> {
    let left = normalize_json_number(left)?;
    let right = normalize_json_number(right)?;
    let left_is_zero = left.digits.as_slice() == b"0";
    let right_is_zero = right.digits.as_slice() == b"0";
    if left_is_zero || right_is_zero {
        return Some(match (left_is_zero, right_is_zero) {
            (true, true) => Ordering::Equal,
            (true, false) if right.negative => Ordering::Greater,
            (true, false) => Ordering::Less,
            (false, true) if left.negative => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => unreachable!("zero branch requires at least one zero"),
        });
    }
    if left.negative != right.negative {
        return Some(if left.negative {
            Ordering::Less
        } else {
            Ordering::Greater
        });
    }
    let mut left_magnitude = left.exponent.clone();
    left_magnitude.add_usize(left.digits.len());
    let mut right_magnitude = right.exponent.clone();
    right_magnitude.add_usize(right.digits.len());
    let magnitude_order = left_magnitude.compare(&right_magnitude);
    let absolute_order = if magnitude_order == Ordering::Equal {
        let width = left.digits.len().max(right.digits.len());
        (0..width)
            .map(|index| {
                left.digits
                    .get(index)
                    .copied()
                    .unwrap_or(b'0')
                    .cmp(&right.digits.get(index).copied().unwrap_or(b'0'))
            })
            .find(|ordering| *ordering != Ordering::Equal)
            .unwrap_or(Ordering::Equal)
    } else {
        magnitude_order
    };
    Some(if left.negative {
        absolute_order.reverse()
    } else {
        absolute_order
    })
}

/// Assert that two values are equal, with context on failure.
///
/// # Example
///
/// ```ignore
/// use ee::testing::{ensure_equal, TestResult};
///
/// fn test_something() -> TestResult {
///     ensure_equal(&actual, &expected, "values should match")
/// }
/// ```
pub fn ensure_equal<T: std::fmt::Debug + PartialEq>(
    actual: &T,
    expected: &T,
    context: &str,
) -> TestResult {
    if actual == expected {
        Ok(())
    } else {
        Err(format!("{context}: expected {expected:?}, got {actual:?}"))
    }
}

/// Assert that a condition is true, with context on failure.
///
/// # Example
///
/// ```ignore
/// use ee::testing::{ensure, TestResult};
///
/// fn test_something() -> TestResult {
///     ensure(value > 0, "value should be positive")
/// }
/// ```
pub fn ensure(condition: bool, context: impl Into<String>) -> TestResult {
    if condition {
        Ok(())
    } else {
        Err(context.into())
    }
}

/// Assert that a string contains a substring.
///
/// # Example
///
/// ```ignore
/// use ee::testing::{ensure_contains, TestResult};
///
/// fn test_error_message() -> TestResult {
///     ensure_contains(&error.to_string(), "not found", "error mentions not found")
/// }
/// ```
pub fn ensure_contains(haystack: &str, needle: &str, context: &str) -> TestResult {
    if haystack.contains(needle) {
        Ok(())
    } else {
        Err(format!(
            "{context}: expected {haystack:?} to contain {needle:?}"
        ))
    }
}

/// Assert that a value is at least a minimum.
///
/// # Example
///
/// ```ignore
/// use ee::testing::{ensure_at_least, TestResult};
///
/// fn test_count() -> TestResult {
///     ensure_at_least(items.len(), 3, "should have at least 3 items")
/// }
/// ```
pub fn ensure_at_least<T: std::fmt::Debug + PartialOrd>(
    actual: T,
    minimum: T,
    context: &str,
) -> TestResult {
    if actual >= minimum {
        Ok(())
    } else {
        Err(format!(
            "{context}: expected at least {minimum:?}, got {actual:?}"
        ))
    }
}

/// Assert that a Result is Ok.
pub fn ensure_ok<T, E: std::fmt::Debug>(result: &Result<T, E>, context: &str) -> TestResult {
    match result {
        Ok(_) => Ok(()),
        Err(e) => Err(format!("{context}: expected Ok, got Err({e:?})")),
    }
}

/// Assert that a Result is Err.
pub fn ensure_err<T: std::fmt::Debug, E>(result: &Result<T, E>, context: &str) -> TestResult {
    match result {
        Ok(v) => Err(format!("{context}: expected Err, got Ok({v:?})")),
        Err(_) => Ok(()),
    }
}

/// Assert that an Option is Some.
pub fn ensure_some<T>(option: &Option<T>, context: &str) -> TestResult {
    match option {
        Some(_) => Ok(()),
        None => Err(format!("{context}: expected Some, got None")),
    }
}

/// Assert that an Option is None.
pub fn ensure_none<T: std::fmt::Debug>(option: &Option<T>, context: &str) -> TestResult {
    match option {
        None => Ok(()),
        Some(v) => Err(format!("{context}: expected None, got Some({v:?})")),
    }
}

// ============================================================================
// Unix socket fixtures
// ============================================================================

/// A fresh temporary directory under the canonical system temp root, for
/// fixtures that bind a Unix socket.
///
/// A socket path must fit `sockaddr_un.sun_path` (108 bytes on Linux, 104 on
/// macOS, both counting the NUL). `tempfile::tempdir()` lives under `TMPDIR`,
/// and on remote build workers that is a per-checkout directory whose length
/// depends on the name of the synced checkout, so a socket bound inside it can
/// fail with "path must be shorter than SUN_LEN" before the test reaches its
/// subject. `/tmp` is short on every Unix host. The directory is owner-only
/// (tempfile's default) and is removed when the guard drops.
///
/// # Errors
///
/// Returns the I/O error if `/tmp` cannot be resolved or the directory cannot
/// be created.
#[cfg(unix)]
pub fn short_socket_tempdir() -> std::io::Result<tempfile::TempDir> {
    let root = std::fs::canonicalize("/tmp")?;
    tempfile::Builder::new().prefix("ee-s-").tempdir_in(root)
}

// ============================================================================
// Out-of-band storage tampering
// ============================================================================

/// Run one raw statement past one schema trigger, then reinstall that trigger.
///
/// Integrity triggers refuse the rows that tamper-detection tests need to
/// stage, such as an evidence span rebound to another workspace. Such rows
/// can still reach a store out of band (a raw file edit, an older writer, a
/// restored archive), and the reader-side checks under test exist for them.
/// This drops `trigger`, runs `sql`, and re-executes the trigger's own
/// compiled `CREATE TRIGGER` text read from `sqlite_master`, so the schema is
/// unchanged afterwards and later writes are guarded as usual. The statements
/// join the caller's open transaction if there is one.
///
/// # Errors
///
/// Returns the database error if the trigger is not installed or a statement
/// fails. A failure after the drop leaves the trigger dropped unless the
/// caller's transaction rolls back.
#[cfg(test)]
pub fn execute_past_trigger(
    db: &crate::db::DbConnection,
    trigger: &str,
    sql: &str,
) -> crate::db::Result<()> {
    let rows = db.query(
        &format!(
            "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = '{}'",
            trigger.replace('\'', "''")
        ),
        &[],
    )?;
    let definition = rows
        .first()
        .and_then(|row| row.get(0).and_then(|value| value.as_str()))
        .map(str::to_owned)
        .ok_or_else(|| crate::db::DbError::MalformedRow {
            operation: crate::db::DbOperation::Query,
            message: format!("trigger {trigger} is not installed"),
        })?;
    db.execute_raw(&format!("DROP TRIGGER {trigger}"))?;
    db.execute_raw(sql)?;
    db.execute_raw(&definition)
}

/// Run one raw statement with every UPDATE trigger on `table` lifted, then
/// reinstall each one from its compiled `CREATE TRIGGER` text.
///
/// FrankenSQLite does not implement changing a row's rowid while its table
/// has any UPDATE trigger, so fixtures that place rows at chosen physical
/// positions (negative, zero, `i64::MIN`/`MAX`) stage them this way. Triggers
/// on other events stay installed. The lifted triggers do not fire for this
/// one statement, so derived state they maintain (workspace generations,
/// count sidecars) is not updated by it: use this only for staging whose
/// derived state the test rebuilds or never reads. The statements join the
/// caller's open transaction if there is one.
///
/// # Errors
///
/// Returns the database error if the trigger catalog cannot be read or a
/// statement fails. A failure after a drop leaves that trigger dropped unless
/// the caller's transaction rolls back.
#[cfg(test)]
pub fn execute_past_update_triggers(
    db: &crate::db::DbConnection,
    table: &str,
    sql: &str,
) -> crate::db::Result<()> {
    let rows = db.query(
        &format!(
            "SELECT name, sql FROM sqlite_master WHERE type = 'trigger' AND tbl_name = '{}' \
             ORDER BY name",
            table.replace('\'', "''")
        ),
        &[],
    )?;
    let mut lifted = Vec::new();
    for row in &rows {
        let (Some(name), Some(definition)) = (
            row.get(0).and_then(|value| value.as_str()),
            row.get(1).and_then(|value| value.as_str()),
        ) else {
            return Err(crate::db::DbError::MalformedRow {
                operation: crate::db::DbOperation::Query,
                message: format!("trigger catalog row for {table} lacks a name or definition"),
            });
        };
        if trigger_fires_on_update(definition) {
            lifted.push((name.to_owned(), definition.to_owned()));
        }
    }
    for (name, _) in &lifted {
        db.execute_raw(&format!("DROP TRIGGER {name}"))?;
    }
    db.execute_raw(sql)?;
    for (_, definition) in &lifted {
        db.execute_raw(definition)?;
    }
    Ok(())
}

/// Whether a compiled `CREATE TRIGGER` statement names UPDATE as its event.
#[cfg(test)]
fn trigger_fires_on_update(definition: &str) -> bool {
    let tokens = definition
        .split_whitespace()
        .map(str::to_ascii_uppercase)
        .collect::<Vec<_>>();
    let mut header = tokens
        .iter()
        .map(String::as_str)
        .skip_while(|token| *token != "TRIGGER")
        .skip(1)
        .peekable();
    if header.peek() == Some(&"IF") {
        // IF NOT EXISTS
        header.nth(2);
    }
    // The trigger name.
    header.next();
    match header.next() {
        Some("BEFORE" | "AFTER") => header.next() == Some("UPDATE"),
        Some("INSTEAD") => header.nth(1) == Some("UPDATE"),
        Some("UPDATE") => true,
        _ => false,
    }
}

// ============================================================================
// Test Builders (EE-TST-002)
// ============================================================================

/// Generate a test memory ID with a numeric suffix.
///
/// # Example
///
/// ```ignore
/// use ee::testing::test_memory_id;
///
/// let id = test_memory_id(1); // "mem_test0000000000000000000001"
/// ```
#[must_use]
pub fn test_memory_id(n: u32) -> String {
    format!("mem_test{n:022}") // 8 + 22 = 30 chars
}

/// Generate a test workspace ID with a numeric suffix.
#[must_use]
pub fn test_workspace_id(n: u32) -> String {
    format!("wsp_test{n:022}") // 8 + 22 = 30 chars
}

/// Generate a test pack ID with a numeric suffix.
#[must_use]
pub fn test_pack_id(n: u32) -> String {
    format!("pack_test{n:022}") // 9 + 22 = 31 chars
}

/// Generate a test audit ID with a numeric suffix.
#[must_use]
pub fn test_audit_id(n: u32) -> String {
    format!("audit_test{n:022}")
}

/// Generate a deterministic test hash from a seed.
#[must_use]
pub fn test_hash(seed: u64) -> String {
    format!("{seed:064x}")
}

// ============================================================================
// Schema-valid public id builders (frankensqlite 0.1.12 CHECK enforcement)
// ============================================================================

/// Build a deterministic, schema-valid public id of exactly `len` chars.
///
/// The database schema in `src/db/mod.rs` enforces
/// `CHECK (id GLOB '<prefix>_*' AND length(id) = <len>)` on every typed-id
/// column. frankensqlite 0.1.12 enforces these CHECKs that 0.1.9 silently
/// ignored, so test fixtures must use ids of the right shape. Production ids
/// are `<prefix>_<crockford-base32>` (see `src/models/id.rs`); the CHECK only
/// constrains the prefix glob and the total length, so this builder emits
/// readable, deterministic fixtures that satisfy the same invariant without
/// minting real UUIDv7 payloads.
///
/// The body is derived from `seed`: its alphanumeric characters lowercased
/// and truncated to fit, then right-padded with `'0'` to the exact length.
/// The same `(prefix, len, seed)` always yields the same id, so
/// cross-references inside a single test stay stable.
///
/// # Panics
///
/// Panics if `len` is too small to hold `"<prefix>_"` plus at least one body
/// character — a programming error in the caller, never reachable from a
/// well-formed prefix/length pair taken from the schema.
#[must_use]
pub fn valid_id(prefix: &str, len: usize, seed: &str) -> String {
    let head_len = prefix.len() + 1; // "<prefix>_"
    assert!(
        len > head_len,
        "id length {len} is too short for prefix `{prefix}_`"
    );
    let body_len = len - head_len;
    let mut body: String = seed
        .chars()
        .filter_map(|character| {
            let lower = character.to_ascii_lowercase();
            lower.is_ascii_alphanumeric().then_some(lower)
        })
        .take(body_len)
        .collect();
    while body.len() < body_len {
        body.push('0');
    }
    format!("{prefix}_{body}")
}

/// Deterministic, schema-valid workspace id (`wsp_…`, 30 chars).
#[must_use]
pub fn wsp(seed: &str) -> String {
    valid_id("wsp", 30, seed)
}

/// Deterministic, schema-valid agent id (`agt_…`, 30 chars).
#[must_use]
pub fn agt(seed: &str) -> String {
    valid_id("agt", 30, seed)
}

/// Deterministic, schema-valid memory id (`mem_…`, 30 chars).
#[must_use]
pub fn mem(seed: &str) -> String {
    valid_id("mem", 30, seed)
}

/// Deterministic memory id that also parses as a typed [`crate::models::MemoryId`].
///
/// [`mem`] satisfies the schema CHECK only: its body is lowercase seed text,
/// not Crockford base32, so every surface that parses a complete memory id
/// (anchor attachment, `--after-memory` cursors, ...) refuses it. This builder
/// encodes the first 16 bytes of `blake3(seed)` as a real `MemoryId`, which is
/// 30 chars with the `mem_` prefix and so satisfies both. The same seed always
/// yields the same id; ids do not sort in seed order.
#[must_use]
pub fn parseable_mem(seed: &str) -> String {
    let digest = blake3::hash(seed.as_bytes());
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest.as_bytes()[..16]);
    crate::models::MemoryId::from_uuid(uuid::Uuid::from_bytes(bytes)).to_string()
}

/// Deterministic, schema-valid import-ledger id (`imp_…`, 30 chars).
#[must_use]
pub fn imp(seed: &str) -> String {
    valid_id("imp", 30, seed)
}

/// Deterministic, schema-valid episode id (`ep_…`, 30 chars).
#[must_use]
pub fn ep(seed: &str) -> String {
    valid_id("ep", 30, seed)
}

/// Deterministic, schema-valid model-registry id (`mdl_…`, 30 chars).
#[must_use]
pub fn mdl(seed: &str) -> String {
    valid_id("mdl", 30, seed)
}

/// Deterministic, schema-valid agent-installation id (`agi_…`, 30 chars).
#[must_use]
pub fn agi(seed: &str) -> String {
    valid_id("agi", 30, seed)
}

/// Deterministic, schema-valid agent-history-source id (`ahs_…`, 30 chars).
#[must_use]
pub fn ahs(seed: &str) -> String {
    valid_id("ahs", 30, seed)
}

/// Deterministic, schema-valid context-pack id (`pack_…`, 31 chars).
#[must_use]
pub fn pack(seed: &str) -> String {
    valid_id("pack", 31, seed)
}

/// Deterministic, schema-valid session id (`sess_…`, 31 chars).
#[must_use]
pub fn sess(seed: &str) -> String {
    valid_id("sess", 31, seed)
}

/// Deterministic, schema-valid procedural-rule id (`rule_…`, 31 chars).
#[must_use]
pub fn rule(seed: &str) -> String {
    valid_id("rule", 31, seed)
}

/// Deterministic, schema-valid memory-link id (`link_…`, 31 chars).
#[must_use]
pub fn link(seed: &str) -> String {
    valid_id("link", 31, seed)
}

/// Deterministic, schema-valid evidence-span id (`ev_…`, 29 chars).
#[must_use]
pub fn ev(seed: &str) -> String {
    valid_id("ev", 29, seed)
}

/// Deterministic, schema-valid audit-log id (`audit_…`, 32 chars).
#[must_use]
pub fn audit(seed: &str) -> String {
    valid_id("audit", 32, seed)
}

/// Deterministic, schema-valid curation-candidate id (`curate_…`, 33 chars).
#[must_use]
pub fn curate(seed: &str) -> String {
    valid_id("curate", 33, seed)
}

/// Deterministic, schema-valid artifact id (`art_…`, 30 chars).
///
/// The artifact CHECK is stricter (`GLOB 'art_[0-9a-f]*'`), so the body must
/// be lowercase hex; we hash `seed` with blake3 (as production does in
/// `src/core/artifact.rs`) and take the first 26 hex digits.
#[must_use]
pub fn art(seed: &str) -> String {
    let digest = blake3::hash(seed.as_bytes()).to_hex();
    format!("art_{}", &digest.as_str()[..26])
}

/// Create a deterministic lab runtime with the given seed.
///
/// The lab runtime provides:
/// - Virtual time (no wall-clock dependencies)
/// - Deterministic task scheduling
/// - Identical execution order for the same seed
///
/// # Example
///
/// ```ignore
/// use ee::testing::{lab_runtime, TEST_SEED};
///
/// let mut runtime = lab_runtime(TEST_SEED);
/// assert_eq!(runtime.steps(), 0);
/// ```
#[must_use]
pub fn lab_runtime(seed: u64) -> LabRuntime {
    LabRuntime::new(LabConfig::new(seed))
}

/// Create a lab runtime with the default test seed.
///
/// Equivalent to `lab_runtime(TEST_SEED)`.
#[must_use]
pub fn default_lab_runtime() -> LabRuntime {
    lab_runtime(TEST_SEED)
}

/// Create a lab runtime with light chaos injection enabled.
///
/// Light chaos is suitable for CI: low probability faults that stress-test
/// error handling without excessive test flakiness.
///
/// Chaos injection includes:
/// - Random cancellations at poll points (1%)
/// - Artificial delays to simulate slow operations (5%)
/// - Spurious wakeups to test waker correctness
#[must_use]
pub fn chaos_lab_runtime(seed: u64) -> LabRuntime {
    LabRuntime::new(LabConfig::new(seed).with_light_chaos())
}

/// Assert that two lab runtimes with the same seed produce identical state.
///
/// This is a contract test: if it fails, determinism is broken.
///
/// # Panics
///
/// Panics if the runtimes have different initial state.
pub fn assert_deterministic_runtimes(seed: u64) {
    let first = lab_runtime(seed);
    let second = lab_runtime(seed);

    assert_eq!(
        first.now(),
        second.now(),
        "Lab runtimes with seed {seed} must have identical start time"
    );
    assert_eq!(
        first.steps(),
        second.steps(),
        "Lab runtimes with seed {seed} must have identical step count"
    );
}

/// Run a synchronous test function with a fresh lab runtime.
///
/// This helper creates a runtime, runs the test, and ensures cleanup.
///
/// # Example
///
/// ```ignore
/// use ee::testing::{with_lab_runtime, TEST_SEED};
///
/// with_lab_runtime(TEST_SEED, |runtime| {
///     // Test logic using the runtime
///     assert_eq!(runtime.steps(), 0);
/// });
/// ```
pub fn with_lab_runtime<F, R>(seed: u64, test_fn: F) -> R
where
    F: FnOnce(&mut LabRuntime) -> R,
{
    let mut runtime = lab_runtime(seed);
    test_fn(&mut runtime)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_2020_12_integer_accepts_integral_decimal_numbers() -> TestResult {
        let schema = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "integer",
            "minimum": 0,
            "maximum": 18446744073709551615_u64
        });
        let maximum_decimal: Value = serde_json::from_str("18446744073709551615.0")
            .map_err(|error| format!("parse u64::MAX decimal fixture: {error}"))?;
        let maximum_exponent: Value = serde_json::from_str("184467440737095516150e-1")
            .map_err(|error| format!("parse u64::MAX exponent fixture: {error}"))?;
        for value in [
            serde_json::json!(0.0),
            serde_json::json!(1.0),
            serde_json::json!(1e3),
            serde_json::json!(u64::MAX),
            maximum_decimal,
            maximum_exponent,
        ] {
            validate_json_schema_instance(&value, &schema).map_err(|error| {
                format!("schema rejected integral JSON number {value}: {error}")
            })?;
        }
        Ok(())
    }

    #[test]
    fn draft_2020_12_uint64_schema_rejects_out_of_domain_numbers() -> TestResult {
        let schema = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "integer",
            "minimum": 0,
            "maximum": 18446744073709551615_u64
        });
        let over_u64: Value = serde_json::from_str("18446744073709551616")
            .map_err(|error| format!("parse over-u64 fixture: {error}"))?;
        let over_u64_decimal: Value = serde_json::from_str("18446744073709551616.0")
            .map_err(|error| format!("parse over-u64 decimal fixture: {error}"))?;
        let near_boundary_fraction: Value = serde_json::from_str("18446744073709551614.5")
            .map_err(|error| format!("parse near-boundary fractional fixture: {error}"))?;
        let huge_exponent: Value = serde_json::from_str("1e9223372036854775808")
            .map_err(|error| format!("parse huge-exponent fixture: {error}"))?;
        let huge_negative: Value = serde_json::from_str("-1e9223372036854775808")
            .map_err(|error| format!("parse huge-negative fixture: {error}"))?;
        for value in [
            serde_json::json!(-1),
            serde_json::json!(1.5),
            over_u64,
            over_u64_decimal,
            near_boundary_fraction,
            huge_exponent.clone(),
        ] {
            if validate_json_schema_instance(&value, &schema).is_ok() {
                return Err(format!(
                    "uint64 schema accepted out-of-domain JSON number {value}"
                ));
            }
        }
        let bounded_number_schema = serde_json::json!({
            "type": "number",
            "maximum": 18446744073709551615_u64
        });
        if validate_json_schema_instance(&huge_exponent, &bounded_number_schema).is_ok() {
            return Err("bounded number schema accepted an extreme positive value".into());
        }
        let bounded_negative_schema = serde_json::json!({
            "type": "number",
            "minimum": -1
        });
        if validate_json_schema_instance(&huge_negative, &bounded_negative_schema).is_ok() {
            return Err("bounded number schema accepted an extreme negative value".into());
        }
        Ok(())
    }

    #[test]
    fn draft_2020_12_numeric_const_and_enum_use_mathematical_equality() -> TestResult {
        let const_schema = serde_json::json!({ "const": 1 });
        let enum_schema = serde_json::json!({ "enum": [0, 1] });
        let nested_schema = serde_json::json!({ "const": { "value": [1] } });
        let unique_schema = serde_json::json!({ "uniqueItems": true });
        for raw in ["1", "1.0", "1e0"] {
            let value: Value = serde_json::from_str(raw)
                .map_err(|error| format!("parse numeric equality fixture {raw}: {error}"))?;
            validate_json_schema_instance(&value, &const_schema)?;
            validate_json_schema_instance(&value, &enum_schema)?;
        }
        let nested: Value = serde_json::from_str(r#"{"value":[1.0]}"#)
            .map_err(|error| format!("parse nested numeric equality fixture: {error}"))?;
        validate_json_schema_instance(&nested, &nested_schema)?;
        for raw in ["[1,1.0]", "[1,1e0]", "[1.0,1e0]"] {
            let value: Value = serde_json::from_str(raw)
                .map_err(|error| format!("parse numeric uniqueness fixture {raw}: {error}"))?;
            if validate_json_schema_instance(&value, &unique_schema).is_ok() {
                return Err(format!(
                    "uniqueItems accepted mathematically duplicate numbers in {raw}"
                ));
            }
        }
        let tiny_a: Value = serde_json::from_str("1e-9223372036854775808")
            .map_err(|error| format!("parse first extreme exponent: {error}"))?;
        let tiny_b: Value = serde_json::from_str("1e-9999999999999999999")
            .map_err(|error| format!("parse second extreme exponent: {error}"))?;
        let mut extreme_const_schema = serde_json::json!({ "const": null });
        extreme_const_schema["const"] = tiny_a.clone();
        validate_json_schema_instance(&tiny_a, &extreme_const_schema)?;
        if validate_json_schema_instance(&tiny_b, &extreme_const_schema).is_ok() {
            return Err("distinct extreme exponents collapsed under const equality".into());
        }
        validate_json_schema_instance(
            &serde_json::Value::Array(vec![tiny_a, tiny_b]),
            &unique_schema,
        )?;
        if validate_json_schema_instance(&serde_json::json!(2), &const_schema).is_ok()
            || validate_json_schema_instance(&serde_json::json!(2), &enum_schema).is_ok()
        {
            return Err("numeric const/enum accepted a mathematically distinct value".into());
        }
        Ok(())
    }

    #[test]
    fn json_schema_boolean_properties_reject_even_explicit_null() -> TestResult {
        let schema = serde_json::json!({"properties": {"allowed": true, "forbidden": false}});
        validate_json_schema_instance(&serde_json::json!({"allowed": null}), &schema)?;
        for value in [
            Value::Null,
            Value::Bool(false),
            serde_json::json!({"nested": 1}),
        ] {
            let invalid = serde_json::json!({"forbidden": value});
            assert!(validate_json_schema_instance(&invalid, &schema).is_err());
        }
        Ok(())
    }

    #[test]
    fn json_schema_contains_requires_matches_and_honors_bounds() -> TestResult {
        let schema = serde_json::json!({
            "type": "array",
            "contains": {"$ref": "#/$defs/refusal"},
            "$defs": {
                "refusal": {
                    "type": "object",
                    "required": ["code"],
                    "properties": {"code": {"const": "output_budget_unsatisfiable"}}
                }
            }
        });
        let refusal = serde_json::json!({"code": "output_budget_unsatisfiable"});
        let warning = serde_json::json!({"code": "cursor_invalid"});
        validate_json_schema_instance(&serde_json::json!([warning, refusal]), &schema)?;
        for invalid in [serde_json::json!([]), serde_json::json!([warning, {}])] {
            ensure(
                validate_json_schema_instance(&invalid, &schema).is_err(),
                "contains must reject an array without a matching item",
            )?;
        }
        let mut bounded = schema.clone();
        bounded["minContains"] = serde_json::json!(0);
        bounded["maxContains"] = serde_json::json!(1);
        validate_json_schema_instance(&serde_json::json!([]), &bounded)?;
        validate_json_schema_instance(&serde_json::json!([refusal]), &bounded)?;
        ensure(
            validate_json_schema_instance(&serde_json::json!([refusal, refusal]), &bounded)
                .is_err(),
            "maxContains must reject too many matching items",
        )?;
        bounded["minContains"] = serde_json::json!(2);
        bounded["maxContains"] = serde_json::json!(2);
        ensure(
            validate_json_schema_instance(&serde_json::json!([refusal, warning]), &bounded)
                .is_err(),
            "minContains counts matches, not total items",
        )?;
        validate_json_schema_instance(&serde_json::json!([refusal, refusal]), &bounded)?;
        validate_json_schema_instance(
            &serde_json::json!([null]),
            &serde_json::json!({"contains": true}),
        )?;
        ensure(
            validate_json_schema_instance(
                &serde_json::json!([null]),
                &serde_json::json!({"contains": false}),
            )
            .is_err(),
            "boolean false contains must match no items",
        )?;
        validate_json_schema_instance(
            &serde_json::json!([]),
            &serde_json::json!({"minContains": 1, "maxContains": 0}),
        )
    }

    // ========================================================================
    // Fixture Constants Tests
    // ========================================================================

    #[test]
    fn test_seed_constant_is_stable() -> TestResult {
        ensure_equal(&TEST_SEED, &42, "TEST_SEED")
    }

    #[test]
    fn test_timestamp_is_valid_rfc3339() -> TestResult {
        chrono::DateTime::parse_from_rfc3339(TEST_TIMESTAMP)
            .map_err(|e| format!("TEST_TIMESTAMP is not valid RFC 3339: {e}"))?;
        Ok(())
    }

    #[test]
    fn test_workspace_id_has_correct_length() -> TestResult {
        ensure_equal(&TEST_WORKSPACE_ID.len(), &30, "workspace ID length")
    }

    #[test]
    fn test_memory_id_has_correct_length() -> TestResult {
        ensure_equal(&TEST_MEMORY_ID.len(), &30, "memory ID length")
    }

    #[test]
    fn test_audit_id_has_correct_length() -> TestResult {
        ensure_equal(&TEST_AUDIT_ID.len(), &32, "audit ID length")
    }

    #[test]
    fn test_pack_id_has_correct_length() -> TestResult {
        ensure_equal(&TEST_PACK_ID.len(), &31, "pack ID length")
    }

    #[test]
    fn test_hash_has_correct_length() -> TestResult {
        ensure_equal(&TEST_HASH.len(), &64, "hash length")
    }

    // ========================================================================
    // Lab Runtime Tests
    // ========================================================================

    #[test]
    fn lab_runtime_is_deterministic() -> TestResult {
        let first = lab_runtime(TEST_SEED);
        let second = lab_runtime(TEST_SEED);

        ensure_equal(&first.now(), &second.now(), "lab runtime start time")?;
        ensure_equal(&first.steps(), &second.steps(), "lab runtime step count")
    }

    #[test]
    fn default_lab_runtime_uses_test_seed() -> TestResult {
        let default = default_lab_runtime();
        let explicit = lab_runtime(TEST_SEED);

        ensure_equal(
            &default.now(),
            &explicit.now(),
            "default runtime matches explicit",
        )
    }

    #[test]
    fn different_seeds_are_accepted() -> TestResult {
        let _first = lab_runtime(TEST_SEED);
        let _second = lab_runtime(TEST_SEED_ALT);
        Ok(())
    }

    #[test]
    fn with_lab_runtime_provides_mutable_access() {
        let initial_steps = with_lab_runtime(TEST_SEED, |runtime| runtime.steps());
        assert_eq!(initial_steps, 0, "fresh runtime has zero steps");
    }

    #[test]
    fn assert_deterministic_runtimes_passes_for_same_seed() {
        assert_deterministic_runtimes(TEST_SEED);
        assert_deterministic_runtimes(TEST_SEED_ALT);
    }

    // ========================================================================
    // Assertion Helper Tests
    // ========================================================================

    #[test]
    fn ensure_equal_passes_for_equal_values() -> TestResult {
        ensure_equal(&42, &42, "integers")?;
        ensure_equal(&"hello", &"hello", "strings")
    }

    #[test]
    fn ensure_equal_fails_for_unequal_values() -> TestResult {
        let result = ensure_equal(&42, &43, "test");
        ensure(result.is_err(), "should fail for unequal values")
    }

    #[test]
    fn ensure_passes_for_true() -> TestResult {
        ensure(true, "condition is true")
    }

    #[test]
    fn ensure_fails_for_false() -> TestResult {
        let result = ensure(false, "test");
        ensure_equal(&result.is_err(), &true, "should fail for false")
    }

    #[test]
    fn ensure_contains_finds_substring() -> TestResult {
        ensure_contains("hello world", "world", "substring found")
    }

    #[test]
    fn ensure_contains_fails_for_missing_substring() -> TestResult {
        let result = ensure_contains("hello", "world", "test");
        ensure(result.is_err(), "should fail for missing substring")
    }

    #[test]
    fn ensure_at_least_passes_for_equal() -> TestResult {
        ensure_at_least(5, 5, "equal values")
    }

    #[test]
    fn ensure_at_least_passes_for_greater() -> TestResult {
        ensure_at_least(10, 5, "greater value")
    }

    #[test]
    fn ensure_at_least_fails_for_less() -> TestResult {
        let result = ensure_at_least(3, 5, "test");
        ensure(result.is_err(), "should fail for less than minimum")
    }

    #[test]
    fn ensure_ok_passes_for_ok() -> TestResult {
        let result: Result<i32, &str> = Ok(42);
        ensure_ok(&result, "should be Ok")
    }

    #[test]
    fn ensure_ok_fails_for_err() -> TestResult {
        let result: Result<i32, &str> = Err("error");
        let check = ensure_ok(&result, "test");
        ensure(check.is_err(), "should fail for Err")
    }

    #[test]
    fn ensure_err_passes_for_err() -> TestResult {
        let result: Result<i32, &str> = Err("error");
        ensure_err(&result, "should be Err")
    }

    #[test]
    fn ensure_some_passes_for_some() -> TestResult {
        ensure_some(&Some(42), "should be Some")
    }

    #[test]
    fn ensure_none_passes_for_none() -> TestResult {
        let none: Option<i32> = None;
        ensure_none(&none, "should be None")
    }

    // ========================================================================
    // Builder Tests
    // ========================================================================

    #[test]
    fn test_memory_id_generates_correct_format() -> TestResult {
        let id = test_memory_id(1);
        ensure_equal(&id.len(), &30, "memory ID length")?;
        ensure(id.starts_with("mem_test"), "starts with mem_test")
    }

    #[test]
    fn test_memory_id_increments_correctly() -> TestResult {
        let id1 = test_memory_id(1);
        let id2 = test_memory_id(2);
        ensure(id1 != id2, "different numbers produce different IDs")
    }

    #[test]
    fn test_workspace_id_generates_correct_format() -> TestResult {
        let id = test_workspace_id(1);
        ensure_equal(&id.len(), &30, "workspace ID length")?;
        ensure(id.starts_with("wsp_test"), "starts with wsp_test")
    }

    #[test]
    fn test_pack_id_generates_correct_format() -> TestResult {
        let id = test_pack_id(1);
        ensure_equal(&id.len(), &31, "pack ID length")?;
        ensure(id.starts_with("pack_test"), "starts with pack_test")
    }

    #[test]
    fn test_audit_id_generates_correct_format() -> TestResult {
        let id = test_audit_id(1);
        ensure_equal(&id.len(), &32, "audit ID length")?;
        ensure(id.starts_with("audit_test"), "starts with audit_test")
    }

    #[test]
    fn test_hash_generates_correct_length() -> TestResult {
        let hash = test_hash(12345);
        ensure_equal(&hash.len(), &64, "hash length")
    }

    #[test]
    fn test_hash_is_deterministic() -> TestResult {
        let hash1 = test_hash(42);
        let hash2 = test_hash(42);
        ensure_equal(&hash1, &hash2, "same seed produces same hash")
    }

    #[test]
    fn trigger_event_parser_reads_only_the_trigger_header() -> TestResult {
        for (definition, fires) in [
            (
                "CREATE TRIGGER audit_log_no_update\nBEFORE UPDATE ON audit_log\nBEGIN SELECT 1; END",
                true,
            ),
            (
                "CREATE TRIGGER IF NOT EXISTS t AFTER UPDATE OF a, b ON x BEGIN SELECT 1; END",
                true,
            ),
            (
                "create trigger v_edit instead of update on v begin select 1; end",
                true,
            ),
            ("CREATE TRIGGER t UPDATE ON x BEGIN SELECT 1; END", true),
            (
                "CREATE TRIGGER trg_x_update AFTER INSERT ON x BEGIN UPDATE y SET a = 1; END",
                false,
            ),
            (
                "CREATE TRIGGER t BEFORE DELETE ON x BEGIN UPDATE y SET a = 1; END",
                false,
            ),
        ] {
            ensure_equal(&trigger_fires_on_update(definition), &fires, definition)?;
        }
        Ok(())
    }

    #[test]
    fn trigger_staging_changes_the_row_and_restores_every_guard() -> TestResult {
        let db = crate::db::DbConnection::open_memory().map_err(|error| error.to_string())?;
        db.migrate().map_err(|error| error.to_string())?;
        let id = crate::db::generate_audit_id();
        db.insert_audit(
            &id,
            &crate::db::CreateAuditInput {
                workspace_id: None,
                actor: None,
                action: "memory.update".to_owned(),
                target_type: None,
                target_id: None,
                details: None,
            },
        )
        .map_err(|error| error.to_string())?;
        let catalog = |db: &crate::db::DbConnection| {
            db.query(
                "SELECT name, sql FROM sqlite_master WHERE type = 'trigger' ORDER BY name",
                &[],
            )
            .map(|rows| {
                rows.iter()
                    .map(|row| {
                        (
                            row.get(0)
                                .and_then(|value| value.as_str())
                                .map(str::to_owned),
                            row.get(1)
                                .and_then(|value| value.as_str())
                                .map(str::to_owned),
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .map_err(|error| error.to_string())
        };
        let scalar = |db: &crate::db::DbConnection, sql: &str| {
            db.query(sql, &[])
                .map_err(|error| error.to_string())?
                .first()
                .and_then(|row| row.get(0))
                .and_then(|value| value.as_i64())
                .ok_or_else(|| format!("no integer from {sql}"))
        };
        let before = catalog(&db)?;
        ensure(!before.is_empty(), "migrated schema installs triggers")?;
        let edit = format!("UPDATE audit_log SET actor = 'staged' WHERE id = '{id}'");
        ensure(
            db.execute_raw(&edit).is_err(),
            "audit_log refuses the edit before staging",
        )?;

        execute_past_trigger(&db, "audit_log_no_update", &edit)
            .map_err(|error| error.to_string())?;
        ensure_equal(
            &scalar(
                &db,
                &format!("SELECT COUNT(*) FROM audit_log WHERE id = '{id}' AND actor = 'staged'"),
            )?,
            &1,
            "named-trigger staging applied the edit",
        )?;
        ensure_equal(
            &catalog(&db)?,
            &before,
            "trigger catalog after named staging",
        )?;

        execute_past_update_triggers(
            &db,
            "audit_log",
            &format!("UPDATE audit_log SET rowid = -9 WHERE id = '{id}'"),
        )
        .map_err(|error| error.to_string())?;
        ensure_equal(
            &scalar(
                &db,
                &format!("SELECT rowid FROM audit_log WHERE id = '{id}'"),
            )?,
            &-9,
            "table-wide staging moved the row",
        )?;
        ensure_equal(
            &catalog(&db)?,
            &before,
            "trigger catalog after table staging",
        )?;
        ensure(
            db.execute_raw(&format!(
                "UPDATE audit_log SET actor = 'unguarded' WHERE id = '{id}'"
            ))
            .is_err(),
            "audit_log still refuses an ordinary edit after staging",
        )
    }
}

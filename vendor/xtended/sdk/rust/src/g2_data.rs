//! Canonical G2 reply metadata for serial data operations.

use std::collections::BTreeMap;

use crate::ConnectionError;
use crate::control::{CommitToken, MAX_DETAILS, valid_detail};
use crate::data::{DataColumn, DataStats, Decimal, End, Failure, Token, invalid, parse_decimal};
use crate::g2_rows::Reader;

pub(crate) fn decode_columns(bytes: &[u8]) -> Result<Vec<DataColumn>, ConnectionError> {
    let mut input = Reader::new(bytes);
    expect_map(&mut input, 1)?;
    key(&mut input, "columns")?;
    input.tag(7)?;
    let count = input.u32()? as usize;
    // Each column needs a map, two four-byte keys, and two tagged strings.
    const MIN_COLUMN_BYTES: usize = 5 + 2 * (4 + 4 + 5);
    if count > input.remaining() / MIN_COLUMN_BYTES {
        return Err(invalid("impossible G2 column count"));
    }
    let mut columns = Vec::new();
    columns
        .try_reserve_exact(count)
        .map_err(|_| ConnectionError::DataResultLimit)?;
    for _ in 0..count {
        expect_map(&mut input, 2)?;
        columns.push(DataColumn {
            name: field(&mut input, "name", string)?.to_owned(),
            declared_type: field(&mut input, "type", string)?.to_owned(),
        });
    }
    input.end()?;
    Ok(columns)
}

pub(crate) fn decode_end(bytes: &[u8]) -> Result<End, ConnectionError> {
    let mut input = Reader::new(bytes);
    let count = read_map(&mut input)?;
    let approximate = field(&mut input, "approximate", boolean)?;
    let commit_id = optional(&mut input, "commit_id", counter)?.map(Decimal);
    let durable = optional(&mut input, "durable", boolean)?;
    let stats = field(&mut input, "stats", read_stats)?;
    let token = optional(&mut input, "token", commit_token)?.map(Token);
    let observed = 2
        + usize::from(commit_id.is_some())
        + usize::from(durable.is_some())
        + usize::from(token.is_some());
    if count != observed {
        return Err(invalid("invalid G2 terminal field count"));
    }
    input.end()?;
    Ok(End {
        stats,
        approximate,
        commit_id,
        durable,
        token,
    })
}

pub(crate) fn decode_error(bytes: &[u8]) -> Result<Failure, ConnectionError> {
    let mut input = Reader::new(bytes);
    let count = read_map(&mut input)?;
    let code = field(&mut input, "code", string)?.to_owned();
    let commit_id = optional(&mut input, "commit_id", counter)?.map(Decimal);
    let details = field(&mut input, "details", read_details)?;
    let durable = optional(&mut input, "durable", boolean)?;
    let message = field(&mut input, "message", string)?.to_owned();
    let op = field(&mut input, "op", string)?.to_owned();
    let retryable = field(&mut input, "retryable", boolean)?;
    let stats = optional(&mut input, "stats", read_stats)?;
    let token = optional(&mut input, "token", commit_token)?.map(Token);
    let observed = 5
        + usize::from(commit_id.is_some())
        + usize::from(durable.is_some())
        + usize::from(stats.is_some())
        + usize::from(token.is_some());
    if count != observed {
        return Err(invalid("invalid G2 error field count"));
    }
    input.end()?;
    Ok(Failure {
        code,
        message,
        op,
        retryable,
        details,
        stats,
        commit_id,
        durable,
        token,
    })
}

fn read_stats(input: &mut Reader<'_>) -> Result<DataStats, ConnectionError> {
    expect_map(input, 16)?;
    Ok(DataStats {
        complete: field(input, "complete", boolean)?,
        durable: field(input, "durable", boolean)?,
        edges_created: field(input, "edges_created", counter)?,
        edges_deleted: field(input, "edges_deleted", counter)?,
        examined: field(input, "examined", counter)?,
        labels_added: field(input, "labels_added", counter)?,
        labels_removed: field(input, "labels_removed", counter)?,
        nodes_created: field(input, "nodes_created", counter)?,
        nodes_deleted: field(input, "nodes_deleted", counter)?,
        plan_cache: field(input, "plan_cache", string)?.to_owned(),
        plan_mode: field(input, "plan_mode", string)?.to_owned(),
        properties_set: field(input, "properties_set", counter)?,
        replan_reason: field(input, "replan_reason", string)?.to_owned(),
        rows: field(input, "rows", counter)?,
        snapshot: field(input, "snapshot", counter)?,
        work_units: field(input, "work_units", counter)?,
    })
}

pub(crate) fn read_details(
    input: &mut Reader<'_>,
) -> Result<BTreeMap<String, i64>, ConnectionError> {
    let count = read_map(input)?;
    if count > MAX_DETAILS {
        return Err(invalid("too many G2 error detail fields"));
    }
    let mut details = BTreeMap::new();
    let mut previous = "";
    for _ in 0..count {
        let key = input.text()?;
        if !valid_detail(key) || key <= previous {
            return Err(invalid("invalid G2 error detail key or order"));
        }
        previous = key;
        input.tag(2)?;
        details.insert(key.to_owned(), input.u64()? as i64);
    }
    Ok(details)
}

pub(crate) fn read_map(input: &mut Reader<'_>) -> Result<usize, ConnectionError> {
    input.tag(8)?;
    Ok(input.u32()? as usize)
}

pub(crate) fn expect_map(input: &mut Reader<'_>, expected: usize) -> Result<(), ConnectionError> {
    if read_map(input)? != expected {
        return Err(invalid("unexpected G2 map field count"));
    }
    Ok(())
}

fn key(input: &mut Reader<'_>, expected: &str) -> Result<(), ConnectionError> {
    if input.text()? != expected {
        return Err(invalid("unexpected or unsorted G2 metadata key"));
    }
    Ok(())
}

pub(crate) fn field<'a, T>(
    input: &mut Reader<'a>,
    name: &str,
    read: impl FnOnce(&mut Reader<'a>) -> Result<T, ConnectionError>,
) -> Result<T, ConnectionError> {
    key(input, name)?;
    read(input)
}

pub(crate) fn optional<'a, T>(
    input: &mut Reader<'a>,
    name: &str,
    read: impl FnOnce(&mut Reader<'a>) -> Result<T, ConnectionError>,
) -> Result<Option<T>, ConnectionError> {
    if input.remaining() == 0 {
        return Ok(None);
    }
    let mut probe = *input;
    if probe.text()? != name {
        return Ok(None);
    }
    let value = read(&mut probe)?;
    *input = probe;
    Ok(Some(value))
}

pub(crate) fn string<'a>(input: &mut Reader<'a>) -> Result<&'a str, ConnectionError> {
    input.tag(4)?;
    input.text()
}

pub(crate) fn counter(input: &mut Reader<'_>) -> Result<u64, ConnectionError> {
    parse_decimal(string(input)?).ok_or_else(|| invalid("noncanonical G2 counter"))
}

pub(crate) fn boolean(input: &mut Reader<'_>) -> Result<bool, ConnectionError> {
    input.tag(1)?;
    match input.byte()? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(invalid("invalid G2 metadata boolean")),
    }
}

pub(crate) fn commit_token(input: &mut Reader<'_>) -> Result<CommitToken, ConnectionError> {
    input.tag(5)?;
    if input.u32()? != 16 {
        return Err(invalid("invalid G2 commit token width"));
    }
    let bytes = input
        .take(16)?
        .try_into()
        .map_err(|_| invalid("truncated G2 commit token"))?;
    Ok(CommitToken::from_bytes(bytes))
}

//! Scoped reads over accepted report versions and their immutable bytes.

use reviewq_protocol::api::reports::table::{ReportTable, ReportTableContent, ReportTableRange};
use reviewq_protocol::api::reports::{
    self as dto, OffsetUnit, ReportDelivery, ReportSection, ReportView, ResolvedQuote, VersionKind,
};
use reviewq_protocol::ids::numbers::{Revision, SafeCount};
use reviewq_protocol::ids::{ReceiptId, ResourceId, RunId};
use reviewq_protocol::timestamp::Timestamp;
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::Error;
use crate::actor::{Actor, ActorScope};
use crate::events::{Snapshot, snapshot};
use crate::hosts::MessageBody;
use crate::markdown::{project_table, require_markdown_budget};
use crate::queue;
use crate::reports::{
    ArtifactStats, ContextRequest, DisplayWindowPosition, DisplayWindowState, MAX_SECTION_SCALARS,
    PageLimit, PublishedFinding, ReportContextRows, ReportReference, ReportSummary, Reports,
};
use crate::rows::{parse, parsed_optional, text};

/// The longest byte range one read of a version's text returns.
const MAX_SOURCE_BYTES: u64 = 64 * 1024;

/// A version's two counts are of its own rows, each read on its table's key prefix.
const VERSION_SELECT: &str = "
    SELECT v.receipt_id, a.sha256, v.parent_receipt_id, v.attention_receipt_id,
        v.reviewed_sha, v.revision_reason, v.full_mr_reviewed_sha, v.coverage, v.verdict,
        (SELECT count(*) FROM report_findings f WHERE f.run_id=v.run_id AND f.receipt_id=v.receipt_id),
        (SELECT count(*) FROM report_changes c WHERE c.run_id=v.run_id AND c.receipt_id=v.receipt_id),
        v.published_at_ms, v.artifact_id,
        a.byte_length, a.total_code_points, a.line_count, a.max_line_bytes,
        v.coverage_source_sha, v.coverage_target_sha, v.kind, v.draft_sequence, v.checked_at_ms
    FROM report_versions v JOIN artifacts a USING(artifact_id)
    WHERE v.run_id=?1";

pub(crate) struct Version {
    pub(crate) summary: ReportSummary,
    pub(crate) artifact_id: String,
    pub(crate) kind: VersionKind,
    /// The draft sequence the version published.
    pub(crate) draft_sequence: Revision,
    /// The cover's `Checked at` time, in Unix milliseconds.
    pub(crate) checked_at_ms: i64,
}

/// Where a page of a run's versions starts: after the version published at this time with this
/// receipt.
#[derive(Clone, Debug)]
pub struct HistoryPosition {
    pub published_at_ms: i64,
    pub receipt_id: ReceiptId,
}

/// A page of a run's versions, newest first, each with the position the page after it starts
/// from, and what the run's report stands at.
pub struct ReportHistoryRows {
    pub items: Vec<(dto::ReportSummary, HistoryPosition)>,
    /// Whether older versions follow the last item.
    pub more: bool,
    pub current_receipt_id: Option<ResourceId>,
    pub delivery: Option<ReportDelivery>,
}

struct SectionSource<'a> {
    artifact_id: &'a str,
    reference: ReportReference,
    stats: &'a ArtifactStats,
}

/// One part of a version's text: its Markdown and the code point it starts at.
struct SourcePart {
    markdown: String,
    scalar_start: u64,
}

impl Reports<'_> {
    /// The current version, or the one `receipt` names, with the run's delivery state, and its
    /// text when `markdown` is set. A run with no version reads as no report.
    pub async fn read_version(
        self,
        actor: Actor,
        run: RunId,
        receipt: Option<ReceiptId>,
        markdown: bool,
    ) -> Result<Snapshot<ReportView>, Error> {
        self.core
            .store()
            .read(move |tx| {
                authorize_run(tx, &actor, &run)?;
                let selected = resolve_receipt(tx, &run, receipt)?;
                let Some(wanted) = selected else {
                    return snapshot(
                        tx,
                        ReportView {
                            report: None,
                            delivery: read_delivery(tx, &run)?,
                            markdown: None,
                            display: None,
                        },
                    );
                };
                let version = version(tx, &run, &wanted)?;
                let body = markdown.then(|| read_markdown(tx, &version)).transpose()?;
                snapshot(
                    tx,
                    ReportView {
                        report: Some(summary(version.summary)?),
                        delivery: read_delivery(tx, &run)?,
                        markdown: body,
                        display: None,
                    },
                )
            })
            .await
    }

    /// One window of a version's display index, with the version it belongs to.
    pub async fn read_window(
        self,
        actor: Actor,
        run: RunId,
        report: ReportReference,
        position: DisplayWindowPosition,
    ) -> Result<Snapshot<(dto::ReportSummary, DisplayWindowState)>, Error> {
        let window = self
            .core
            .report_display_window(actor, run, report, position)
            .await?;
        Ok(Snapshot {
            value: (summary(window.value.report)?, window.value.state),
            cursor: window.cursor,
        })
    }

    /// Where `text` occurs in the version, when it occurs exactly once.
    pub async fn resolve_quote(
        self,
        actor: Actor,
        run: RunId,
        report: ReportReference,
        text: MessageBody,
    ) -> Result<Snapshot<ResolvedQuote>, Error> {
        self.core
            .store()
            .read(move |tx| {
                let version = authorized_version(tx, &actor, &run, &report)?;
                let result = super::quotes::resolve(tx, &version, text.as_str())?;
                snapshot(
                    tx,
                    ResolvedQuote {
                        receipt_id: resource(&report.receipt_id)?,
                        sha256: report.hash,
                        result,
                    },
                )
            })
            .await
    }

    /// A page of the run's versions, newest first, after `after`.
    pub async fn read_history(
        self,
        actor: Actor,
        run: RunId,
        after: Option<HistoryPosition>,
        limit: PageLimit,
    ) -> Result<Snapshot<ReportHistoryRows>, Error> {
        let limit = limit.get();
        self.core
            .store()
            .read(move |tx| {
                authorize_run(tx, &actor, &run)?;
                let (time, receipt) = after.as_ref().map_or((None, ""), |p| {
                    (Some(p.published_at_ms), p.receipt_id.as_str())
                });
                let sql = format!(
                    "{VERSION_SELECT}
                    AND (?2 IS NULL OR (v.published_at_ms, v.receipt_id) < (?2, ?3))
                    ORDER BY v.published_at_ms DESC, v.receipt_id DESC LIMIT ?4"
                );
                let mut statement = tx.prepare_cached(&sql)?;
                let mut rows = statement.query(params![run.as_str(), time, receipt, limit + 1])?;
                let mut items = Vec::with_capacity(usize::from(limit));
                let mut more = false;
                while let Some(row) = rows.next()? {
                    if items.len() == usize::from(limit) {
                        more = true;
                        break;
                    }
                    items.push(history_row(row)?);
                }
                snapshot(
                    tx,
                    ReportHistoryRows {
                        items,
                        more,
                        current_receipt_id: current_receipt(tx, &run)?
                            .as_ref()
                            .map(resource)
                            .transpose()?,
                        delivery: read_delivery(tx, &run)?,
                    },
                )
            })
            .await
    }

    /// A page of the findings, changes, dispositions or sections of the current version, or
    /// of the one `request` names, as the report page shows them.
    pub async fn read_context(
        self,
        actor: Actor,
        run: RunId,
        request: ContextRequest,
    ) -> Result<Snapshot<ReportContextRows>, Error> {
        self.core
            .store()
            .read(move |tx| {
                authorize_run(tx, &actor, &run)?;
                snapshot(
                    tx,
                    super::version_context::read(tx, &run, request, super::version_context::item)?,
                )
            })
            .await
    }

    /// A page of a version's findings as the managing tools read them, each with its kind,
    /// its outcome and, when `request` asks, its full text. `request` names the findings
    /// collection.
    pub async fn read_findings(
        self,
        actor: Actor,
        run: RunId,
        request: ContextRequest,
    ) -> Result<Snapshot<ReportContextRows<PublishedFinding>>, Error> {
        self.core
            .store()
            .read(move |tx| {
                authorize_run(tx, &actor, &run)?;
                snapshot(
                    tx,
                    super::version_context::read(
                        tx,
                        &run,
                        request,
                        super::version_context::finding,
                    )?,
                )
            })
            .await
    }

    /// `characters` code points of the current version's text, or of the one `receipt`
    /// names, from code point `offset`.
    pub async fn read_section(
        self,
        actor: Actor,
        run: RunId,
        receipt: Option<ReceiptId>,
        offset: u64,
        characters: u32,
    ) -> Result<Snapshot<ReportSection>, Error> {
        if !(1..=MAX_SECTION_SCALARS).contains(&characters) {
            return Err(Error::InvalidRequest);
        }
        self.core
            .store()
            .read(move |tx| {
                authorize_run(tx, &actor, &run)?;
                let selected = resolve_receipt(tx, &run, receipt)?.ok_or(Error::NotFound)?;
                let version = version(tx, &run, &selected)?;
                let value = section(
                    tx,
                    SectionSource {
                        artifact_id: &version.artifact_id,
                        reference: version.summary.reference,
                        stats: &version.summary.stats,
                    },
                    offset,
                    characters,
                )?;
                snapshot(tx, value)
            })
            .await
    }

    /// The table of a version's text that holds `byte_offset`, a page of its rows, or the
    /// Markdown around it when the offset is outside the table's rows. A version with no
    /// table reads as none. Each read checks the actor's reach again.
    pub async fn read_table(
        self,
        actor: Actor,
        run: RunId,
        reference: ReportReference,
        byte_offset: u64,
    ) -> Result<Snapshot<ReportTable>, Error> {
        let authorized = self
            .read_version(
                actor.clone(),
                run.clone(),
                Some(reference.receipt_id.clone()),
                false,
            )
            .await?;
        let report = authorized.value.report.ok_or(Error::NotFound)?;
        if report.reference.receipt_id.as_str() != reference.receipt_id.as_str()
            || report.reference.sha256 != reference.hash
        {
            return Err(Error::PreconditionFailed);
        }
        let byte_length = report.stats.byte_length.get();
        if byte_offset > byte_length {
            return Err(Error::InvalidRequest);
        }
        let mut cursor = authorized.cursor;
        let mut range = None;
        let mut table_start = None;
        let mut table_end = None;
        if let Some(index) = self
            .core
            .markdown()
            .table_pages(reference.hash.clone(), byte_length, |ordinal| {
                let (actor, run, reference) = (actor.clone(), run.clone(), reference.clone());
                async move { self.read_chunk(actor, run, reference, ordinal).await }
            })
            .await?
        {
            table_start = Some(count(index.start)?);
            table_end = Some(count(index.end)?);
            let context = index.report_context(byte_offset, byte_length);
            let group = context.is_none().then(|| index.report_group(byte_offset));
            let (bytes, previous, next) = if let Some(context) = context {
                (context.bytes, context.previous, context.next)
            } else {
                let group = group.as_ref().ok_or(Error::Internal)?;
                (group.bytes.clone(), group.previous, group.next)
            };
            let source = self
                .read_source(actor, run, reference.clone(), bytes.clone())
                .await?;
            cursor = source.cursor;
            let content = match group {
                Some(group) => ReportTableContent::Table {
                    page: project_table(index.page(&group, source.value.markdown))?,
                },
                None => ReportTableContent::Markdown {
                    markdown: source.value.markdown,
                },
            };
            range = Some(ReportTableRange {
                byte_start: count(bytes.start)?,
                byte_end: count(bytes.end)?,
                scalar_start: count(source.value.scalar_start)?,
                previous_byte: previous.map(count).transpose()?,
                next_byte: next.map(count).transpose()?,
                content,
            });
        }
        Ok(Snapshot {
            value: ReportTable {
                receipt_id: resource(&reference.receipt_id)?,
                sha256: reference.hash,
                table_start,
                table_end,
                range,
            },
            cursor,
        })
    }

    /// The stored chunk `ordinal` of a version's text, or `None` past its last chunk.
    pub async fn read_chunk(
        self,
        actor: Actor,
        run: RunId,
        report: ReportReference,
        ordinal: u64,
    ) -> Result<Option<Vec<u8>>, Error> {
        let ordinal = i64::try_from(ordinal).map_err(|_| Error::InvalidRequest)?;
        self.core
            .store()
            .read(move |tx| {
                authorize_run(tx, &actor, &run)?;
                let (hash, chunk): (String, Option<Vec<u8>>) = tx.query_row(
                "SELECT a.sha256, c.raw FROM report_versions v JOIN artifacts a USING(artifact_id)
                 LEFT JOIN artifact_chunks c ON c.artifact_id=a.artifact_id AND c.ordinal=?3
                 WHERE v.run_id=?1 AND v.receipt_id=?2",
                params![run.as_str(), report.receipt_id.as_str(), ordinal],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional()?.ok_or(Error::NotFound)?;
                if hash != report.hash.as_str() {
                    return Err(Error::PreconditionFailed);
                }
                Ok(chunk)
            })
            .await
    }

    /// The bytes `bytes` of a version's text, at most 64 KiB, which must start and end on a
    /// character.
    async fn read_source(
        self,
        actor: Actor,
        run: RunId,
        report: ReportReference,
        bytes: std::ops::Range<u64>,
    ) -> Result<Snapshot<SourcePart>, Error> {
        if bytes.start >= bytes.end || bytes.end - bytes.start > MAX_SOURCE_BYTES {
            return Err(Error::InvalidRequest);
        }
        self.core
            .store()
            .read(move |tx| {
                let version = authorized_version(tx, &actor, &run, &report)?;
                if bytes.end > version.summary.stats.byte_length {
                    return Err(Error::CursorExpired);
                }
                let part = read_artifact_bytes(tx, &version.artifact_id, bytes.start, bytes.end)?;
                let scalar_start = part.first_scalar.ok_or(Error::CursorExpired)?;
                let markdown = String::from_utf8(part.bytes).map_err(|_| Error::CursorExpired)?;
                snapshot(
                    tx,
                    SourcePart {
                        markdown,
                        scalar_start,
                    },
                )
            })
            .await
    }
}
pub(crate) fn authorize_run(
    connection: &Connection,
    actor: &Actor,
    run: &RunId,
) -> Result<(), Error> {
    let access = queue::scope(connection, actor)?;
    let review = if let ActorScope::AgentSession(identity) = actor.scope() {
        let lead = queue::lead_for_run(connection, run)?.ok_or(Error::NotFound)?;
        if identity != lead.binding().identity() {
            return Err(Error::NotFound);
        }
        lead.review_id().clone()
    } else {
        let review = connection
            .query_row(
                "SELECT review_id FROM runs WHERE run_id=?1",
                [run.as_str()],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .ok_or(Error::NotFound)?;
        parse(&review)?
    };
    queue::allow_review(
        connection,
        access,
        &review,
        &queue::identity(connection, &review)?,
    )
}

pub(crate) fn current_receipt(
    connection: &Connection,
    run: &RunId,
) -> Result<Option<ReceiptId>, Error> {
    let current = connection
        .query_row(
            "SELECT receipt_id FROM report_heads WHERE run_id=?1",
            [run.as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    current.as_deref().map(parse).transpose()
}

fn resolve_receipt(
    connection: &Connection,
    run: &RunId,
    receipt: Option<ReceiptId>,
) -> Result<Option<ReceiptId>, Error> {
    match receipt {
        Some(receipt) => Ok(Some(receipt)),
        None => current_receipt(connection, run),
    }
}

fn read_delivery(connection: &Connection, run: &RunId) -> Result<Option<ReportDelivery>, Error> {
    let mut statement = connection.prepare_cached(
        "WITH failure AS (
            SELECT NULL AS receipt_id, 'failed' AS delivery, reason, 0 AS priority
            FROM report_delivery_failures WHERE run_id=?1 AND state='unresolved'
            ORDER BY occurred_at_ms DESC, failure_id DESC LIMIT 1
         ), head AS (
            SELECT receipt_id, 'saved' AS delivery, NULL AS reason, 1 AS priority
            FROM report_heads WHERE run_id=?1
         )
         SELECT receipt_id, delivery, reason, priority FROM failure
         UNION ALL SELECT receipt_id, delivery, reason, priority FROM head
         ORDER BY priority LIMIT 1",
    )?;
    let mut rows = statement.query([run.as_str()])?;
    rows.next()?
        .map(|row| {
            Ok(ReportDelivery {
                receipt_id: parsed_optional(row, 0)?,
                state: parse(text(row, 1)?)?,
                reason: row.get(2)?,
            })
        })
        .transpose()
}

pub(crate) fn authorized_version(
    connection: &Connection,
    actor: &Actor,
    run: &RunId,
    reference: &ReportReference,
) -> Result<Version, Error> {
    authorize_run(connection, actor, run)?;
    let version = version(connection, run, &reference.receipt_id)?;
    if version.summary.reference.hash != reference.hash {
        return Err(Error::PreconditionFailed);
    }
    Ok(version)
}

pub(crate) fn version(
    connection: &Connection,
    run: &RunId,
    receipt: &ReceiptId,
) -> Result<Version, Error> {
    let sql = format!("{VERSION_SELECT} AND v.receipt_id=?2");
    let mut statement = connection.prepare_cached(&sql)?;
    let mut rows = statement.query(params![run.as_str(), receipt.as_str()])?;
    decode_version(rows.next()?.ok_or(Error::NotFound)?)
}

fn decode_version(row: &Row<'_>) -> Result<Version, Error> {
    Ok(Version {
        artifact_id: row.get(12)?,
        kind: text(row, 19)?
            .parse::<VersionKind>()
            .map_err(|_| Error::Internal)?,
        draft_sequence: Revision::try_from(row.get::<_, i64>(20)?).map_err(|_| Error::Internal)?,
        checked_at_ms: row.get(21)?,
        summary: ReportSummary {
            reference: ReportReference {
                receipt_id: parse(text(row, 0)?)?,
                hash: parse(text(row, 1)?)?,
            },
            parent_receipt_id: parsed_optional(row, 2)?,
            attention_receipt_id: parse(text(row, 3)?)?,
            reviewed_sha: parsed_optional(row, 4)?,
            revision_reason: row.get(5)?,
            full_mr_reviewed_sha: parsed_optional(row, 6)?,
            coverage: parse(text(row, 7)?)?,
            coverage_source_sha: parsed_optional(row, 17)?,
            coverage_target_sha: parsed_optional(row, 18)?,
            verdict: parse(text(row, 8)?)?,
            finding_count: read_count(row, 9)?,
            change_count: read_count(row, 10)?,
            published_at_ms: row.get(11)?,
            stats: decode_stats(row, 13)?,
        },
    })
}

/// One row of `VERSION_SELECT` as the version list shows it, with its place in the list.
fn history_row(row: &Row<'_>) -> Result<(dto::ReportSummary, HistoryPosition), Error> {
    let receipt = text(row, 0)?;
    let published_at_ms = row.get(11)?;
    let summary = dto::ReportSummary {
        reference: dto::ReportReference {
            receipt_id: parse(receipt)?,
            sha256: parse(text(row, 1)?)?,
        },
        parent_receipt_id: parsed_optional(row, 2)?,
        attention_receipt_id: parse(text(row, 3)?)?,
        reviewed_sha: parsed_optional(row, 4)?,
        revision_reason: row.get(5)?,
        full_mr_reviewed_sha: parsed_optional(row, 6)?,
        coverage: parse(text(row, 7)?)?,
        coverage_source_sha: parsed_optional(row, 17)?,
        coverage_target_sha: parsed_optional(row, 18)?,
        verdict: parse(text(row, 8)?)?,
        finding_count: count(read_count(row, 9)?)?,
        change_count: count(read_count(row, 10)?)?,
        published_at: published_at(published_at_ms)?,
        stats: dto::ArtifactStats {
            byte_length: count(read_count(row, 13)?)?,
            total_code_points: count(read_count(row, 14)?)?,
            line_count: count(read_count(row, 15)?)?,
            max_line_bytes: count(read_count(row, 16)?)?,
        },
    };
    let position = HistoryPosition {
        published_at_ms,
        receipt_id: parse(receipt)?,
    };
    Ok((summary, position))
}

/// A version's facts as a reply carries them.
fn summary(value: ReportSummary) -> Result<dto::ReportSummary, Error> {
    let stats = value.stats;
    Ok(dto::ReportSummary {
        reference: reference(value.reference)?,
        parent_receipt_id: value.parent_receipt_id.as_ref().map(resource).transpose()?,
        attention_receipt_id: resource(&value.attention_receipt_id)?,
        reviewed_sha: value.reviewed_sha,
        revision_reason: value.revision_reason,
        full_mr_reviewed_sha: value.full_mr_reviewed_sha,
        coverage: value.coverage,
        coverage_source_sha: value.coverage_source_sha,
        coverage_target_sha: value.coverage_target_sha,
        verdict: value.verdict,
        finding_count: count(value.finding_count)?,
        change_count: count(value.change_count)?,
        published_at: published_at(value.published_at_ms)?,
        stats: dto::ArtifactStats {
            byte_length: count(stats.byte_length)?,
            total_code_points: count(stats.total_code_points)?,
            line_count: count(stats.line_count)?,
            max_line_bytes: count(stats.max_line_bytes)?,
        },
    })
}

/// A version's receipt and hash as a reply carries them.
pub(super) fn reference(value: ReportReference) -> Result<dto::ReportReference, Error> {
    Ok(dto::ReportReference {
        receipt_id: resource(&value.receipt_id)?,
        sha256: value.hash,
    })
}

pub(super) fn resource(receipt: &ReceiptId) -> Result<ResourceId, Error> {
    ResourceId::new(receipt.as_str()).map_err(|_| Error::Internal)
}

/// A stored count or offset as a reply carries it.
pub(super) fn count(value: u64) -> Result<SafeCount, Error> {
    SafeCount::new(value).ok_or(Error::Internal)
}

fn published_at(ms: i64) -> Result<Timestamp, Error> {
    Timestamp::from_unix_milliseconds(ms).ok_or(Error::Internal)
}

pub(crate) fn read_count(row: &Row<'_>, column: usize) -> Result<u64, Error> {
    u64::try_from(row.get::<_, i64>(column)?).map_err(|_| Error::Internal)
}

fn decode_stats(row: &Row<'_>, start: usize) -> Result<ArtifactStats, Error> {
    Ok(ArtifactStats {
        byte_length: read_count(row, start)?,
        total_code_points: read_count(row, start + 1)?,
        line_count: read_count(row, start + 2)?,
        max_line_bytes: read_count(row, start + 3)?,
    })
}

pub(crate) fn read_markdown(connection: &Connection, version: &Version) -> Result<String, Error> {
    let stats = &version.summary.stats;
    require_markdown_budget(stats)?;
    let range = read_artifact_bytes(connection, &version.artifact_id, 0, stats.byte_length)?;
    String::from_utf8(range.bytes).map_err(|_| Error::Internal)
}

pub(crate) struct ArtifactBytes {
    pub(crate) bytes: Vec<u8>,
    pub(crate) first_scalar: Option<u64>,
}

/// Copy only a byte range, using the leading chunk's indexed byte key for both coordinates.
pub(crate) fn read_artifact_bytes(
    connection: &Connection,
    artifact: &str,
    start: u64,
    end: u64,
) -> Result<ArtifactBytes, Error> {
    if start > end {
        return Err(Error::Internal);
    }
    let mut result = Vec::with_capacity((end - start) as usize);
    if start == end {
        return Ok(ArtifactBytes {
            bytes: result,
            first_scalar: None,
        });
    }
    let mut first_scalar = None;
    let mut statement = connection.prepare_cached(
        "SELECT byte_start, scalar_start, raw FROM artifact_chunks
         WHERE artifact_id=?1 AND byte_start >= (
             SELECT byte_start FROM artifact_chunks WHERE artifact_id=?1 AND byte_start<=?2
             ORDER BY byte_start DESC LIMIT 1
         ) AND byte_start<?3 ORDER BY byte_start",
    )?;
    let mut rows = statement.query(params![artifact, start as i64, end as i64])?;
    let mut next = start;
    while let Some(row) = rows.next()? {
        let offset = read_count(row, 0)?;
        let bytes = raw(row, 2)?;
        let skip = next.checked_sub(offset).ok_or(Error::Internal)?;
        // Only the first chunk may start before the next expected byte.
        if skip >= bytes.len() as u64 || (!result.is_empty() && skip != 0) {
            return Err(Error::Internal);
        }
        if result.is_empty() {
            let chunk_scalar = read_count(row, 1)?;
            // A byte address inside an encoded scalar is not a valid block start.
            first_scalar = str::from_utf8(&bytes[..skip as usize])
                .ok()
                .and_then(|prefix| chunk_scalar.checked_add(prefix.chars().count() as u64));
        }
        let take = (end - next).min(bytes.len() as u64 - skip);
        result.extend_from_slice(&bytes[skip as usize..(skip + take) as usize]);
        next += take;
    }
    if next != end {
        return Err(Error::Internal);
    }
    Ok(ArtifactBytes {
        bytes: result,
        first_scalar,
    })
}

fn section(
    connection: &Connection,
    source: SectionSource<'_>,
    offset: u64,
    characters: u32,
) -> Result<ReportSection, Error> {
    let total = source.stats.total_code_points;
    let (text, end) = section_text(connection, source.artifact_id, total, offset, characters)?;
    Ok(ReportSection {
        report: reference(source.reference)?,
        text,
        offset: count(offset)?,
        next_offset: (end < total).then_some(end).map(count).transpose()?,
        total_code_points: count(total)?,
        offset_unit: OffsetUnit::UnicodeCodepoints,
    })
}

fn section_text(
    connection: &Connection,
    artifact: &str,
    total: u64,
    offset: u64,
    characters: u32,
) -> Result<(String, u64), Error> {
    if offset > total {
        return Err(Error::RangeNotSatisfiable);
    }
    let end = (offset + u64::from(characters)).min(total);
    let mut text = String::new();
    if offset < end {
        let first = connection.query_row(
            "SELECT ordinal FROM artifact_chunks WHERE artifact_id=?1 AND scalar_start<=?2
             ORDER BY scalar_start DESC LIMIT 1",
            params![artifact, offset as i64],
            |row| row.get::<_, i64>(0),
        )?;
        let mut statement = connection.prepare_cached(
            "SELECT scalar_start, raw FROM artifact_chunks
             WHERE artifact_id=?1 AND ordinal>=?2 AND scalar_start<?3 ORDER BY ordinal",
        )?;
        let mut rows = statement.query(params![artifact, first, end as i64])?;
        let mut next = offset;
        while let Some(row) = rows.next()? {
            let start = read_count(row, 0)?;
            let chunk = std::str::from_utf8(raw(row, 1)?).map_err(|_| Error::Internal)?;
            let skip = next.checked_sub(start).ok_or(Error::Internal)? as usize;
            for scalar in chunk.chars().skip(skip).take((end - next) as usize) {
                text.push(scalar);
                next += 1;
            }
        }
        if next != end {
            return Err(Error::Internal);
        }
    }
    Ok((text, end))
}

pub(crate) fn raw<'row>(row: &'row Row<'_>, column: usize) -> Result<&'row [u8], Error> {
    row.get_ref(column)?.as_blob().map_err(|_| Error::Internal)
}

/// Check an accepted report attachment and its exact Unicode scalar selection in the admission transaction.
pub(crate) fn authorize_feedback(
    connection: &Connection,
    run: &RunId,
    reference: &crate::hosts::ReportRef,
) -> Result<Option<ReceiptId>, Error> {
    let stored = version(connection, run, &reference.receipt_id)?;
    if stored.summary.reference.hash != reference.report_hash {
        return Err(Error::PreconditionFailed);
    }
    if let Some(quote) = &reference.quote {
        let (slice, _) = section_text(
            connection,
            &stored.artifact_id,
            stored.summary.stats.total_code_points,
            quote.offset(),
            quote.length() as u32,
        )?;
        if slice != quote.text().as_str() {
            return Err(Error::PreconditionFailed);
        }
    }
    current_receipt(connection, run)
}

//! Render HTML report from timing tracking data.

use std::borrow::Cow;
use std::io::Write;

use cargo_util::collections::HashMap;
use cargo_util::collections::IndexMap;
use itertools::Itertools as _;

use super::CompilationSection;
use super::UnitData;
use crate::CargoResult;
use crate::util::HumanBytes;

/// Name of an individual compilation section.
#[derive(Clone, Hash, Eq, PartialEq)]
pub enum SectionName {
    Frontend,
    Codegen,
    Named(String),
    Other,
}

impl SectionName {
    /// Lower case name.
    fn name(&self) -> Cow<'static, str> {
        match self {
            SectionName::Frontend => "frontend".into(),
            SectionName::Codegen => "codegen".into(),
            SectionName::Named(n) => n.to_lowercase().into(),
            SectionName::Other => "other".into(),
        }
    }

    fn capitalized_name(&self) -> String {
        // Make the first "letter" uppercase. We could probably just assume ASCII here, but this
        // should be Unicode compatible.
        fn capitalize(s: &str) -> String {
            let first_char = s
                .chars()
                .next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_default();
            format!("{first_char}{}", s.chars().skip(1).collect::<String>())
        }
        capitalize(&self.name())
    }
}

impl serde::ser::Serialize for SectionName {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.name().serialize(serializer)
    }
}

/// Postprocessed section data that has both start and an end.
#[derive(Copy, Clone, serde::Serialize)]
pub struct SectionData {
    /// Start (relative to the start of the unit)
    pub start: f64,
    /// End (relative to the start of the unit)
    pub end: f64,
}

impl SectionData {
    fn duration(&self) -> f64 {
        (self.end - self.start).max(0.0)
    }
}

/// Concurrency tracking information.
#[derive(serde::Serialize)]
pub struct Concurrency {
    /// Time as an offset in seconds from `Timings::start`.
    t: f64,
    /// Number of units currently running.
    active: usize,
    /// Number of units that could run, but are waiting for a jobserver token.
    waiting: usize,
    /// Number of units that are not yet ready, because they are waiting for
    /// dependencies to finish.
    inactive: usize,
}

pub struct RenderContext<'a> {
    /// A rendered string of when compilation started.
    pub start_str: String,
    /// A summary of the root units.
    ///
    /// Tuples of `(package_description, target_descriptions)`.
    pub root_units: Vec<(String, Vec<String>)>,
    /// The build profile.
    pub profile: String,
    /// Total number of fresh units.
    pub total_fresh: u32,
    /// Total number of dirty units.
    pub total_dirty: u32,
    /// Time tracking for each individual unit.
    pub unit_data: Vec<UnitData>,
    /// Concurrency-tracking information. This is periodically updated while
    /// compilation progresses.
    pub concurrency: Vec<Concurrency>,
    /// Recorded CPU states, stored as tuples. First element is when the
    /// recording was taken and second element is percentage usage of the
    /// system.
    pub cpu_usage: &'a [(f64, f64)],
    /// Compiler version info, i.e., `rustc 1.92.0-beta.2 (0a411606e 2025-10-31)`.
    pub rustc_version: String,
    /// The host tuple (arch-platform-OS).
    pub host: String,
    /// The requested target platforms of compilation for this build.
    pub requested_targets: Vec<String>,
    /// The number of jobs specified for this build.
    pub jobs: u32,
    /// Available parallelism of the compilation environment.
    pub num_cpus: Option<u64>,
    /// Fatal error during the build.
    pub error: &'a Option<anyhow::Error>,
}

/// Writes an HTML report.
pub fn write_html(ctx: RenderContext<'_>, f: &mut impl Write) -> CargoResult<()> {
    // The last concurrency record should equal to the last unit finished time.
    let duration = ctx.concurrency.last().map(|c| c.t).unwrap_or(0.0);
    let roots: Vec<&str> = ctx
        .root_units
        .iter()
        .map(|(name, _targets)| name.as_str())
        .collect();
    f.write_all(HTML_TMPL.replace("{ROOTS}", &roots.join(", ")).as_bytes())?;
    write_summary_table(&ctx, f, duration)?;
    f.write_all(HTML_CANVAS.as_bytes())?;
    write_unit_table(&ctx, f)?;
    // It helps with pixel alignment to use whole numbers.
    writeln!(
        f,
        "<script>\n\
         DURATION = {};",
        f64::ceil(duration) as u32
    )?;
    write_js_data(&ctx, f)?;
    write!(
        f,
        "{}\n\
         </script>\n\
         </body>\n\
         </html>\n\
         ",
        include_str!("timings.js")
    )?;

    Ok(())
}

/// Render the summary table.
fn write_summary_table(
    ctx: &RenderContext<'_>,
    f: &mut impl Write,
    duration: f64,
) -> CargoResult<()> {
    let targets = ctx
        .root_units
        .iter()
        .map(|(name, targets)| format!("{} ({})", name, targets.join(", ")))
        .collect::<Vec<_>>()
        .join("<br>");

    let total_units = ctx.total_fresh + ctx.total_dirty;

    let time_human = if duration > 60.0 {
        format!(" ({}m {:.1}s)", duration as u32 / 60, duration % 60.0)
    } else {
        "".to_string()
    };
    let total_time = format!("{:.1}s{}", duration, time_human);

    let max_concurrency = ctx.concurrency.iter().map(|c| c.active).max().unwrap_or(0);
    let num_cpus = ctx
        .num_cpus
        .map(|x| x.to_string())
        .unwrap_or_else(|| "n/a".into());

    let requested_targets = ctx.requested_targets.join(", ");

    let error_msg = match ctx.error {
        Some(e) => format!(r#"<tr><td class="error-text">Error:</td><td>{e}</td></tr>"#),
        None => "".to_string(),
    };

    let RenderContext {
        start_str,
        profile,
        total_fresh,
        total_dirty,
        rustc_version,
        host,
        jobs,
        ..
    } = &ctx;

    write!(
        f,
        r#"
<table class="my-table summary-table">
<tr>
<td>Targets:</td><td>{targets}</td>
</tr>
<tr>
<td>Profile:</td><td>{profile}</td>
</tr>
<tr>
<td>Fresh units:</td><td>{total_fresh}</td>
</tr>
<tr>
<td>Dirty units:</td><td>{total_dirty}</td>
</tr>
<tr>
<td>Total units:</td><td>{total_units}</td>
</tr>
<tr>
<td>Max concurrency:</td><td>{max_concurrency} (jobs={jobs} ncpu={num_cpus})</td>
</tr>
<tr>
<td>Build start:</td><td>{start_str}</td>
</tr>
<tr>
<td>Total time:</td><td>{total_time}</td>
</tr>
<tr>
<td>rustc:</td><td>{rustc_version}<br>Host: {host}<br>Target: {requested_targets}</td>
</tr>
{error_msg}
</table>
"#,
    )?;
    Ok(())
}

/// Write timing data in JavaScript. Primarily for `timings.js` to put data
/// in a `<script>` HTML element to draw graphs.
fn write_js_data(ctx: &RenderContext<'_>, f: &mut impl Write) -> CargoResult<()> {
    writeln!(
        f,
        "const UNIT_DATA = {};",
        serde_json::to_string_pretty(&ctx.unit_data)?
    )?;
    writeln!(
        f,
        "const CONCURRENCY_DATA = {};",
        serde_json::to_string_pretty(&ctx.concurrency)?
    )?;
    writeln!(
        f,
        "const CPU_USAGE = {};",
        serde_json::to_string_pretty(&ctx.cpu_usage)?
    )?;
    Ok(())
}

/// Render the table of all units.
fn write_unit_table(ctx: &RenderContext<'_>, f: &mut impl Write) -> CargoResult<()> {
    let mut units: Vec<_> = ctx.unit_data.iter().collect();
    units.sort_unstable_by(|a, b| b.duration.partial_cmp(&a.duration).unwrap());

    let aggregated: Vec<Option<_>> = units.iter().map(|u| u.sections.as_ref()).collect();

    let headers: Vec<_> = aggregated
        .iter()
        .find_map(|s| s.as_ref())
        .map(|sections| {
            sections
                .iter()
                // We don't want to show the "Other" section in the table,
                // as it is usually a tiny portion out of the entire unit.
                .filter(|(name, _)| !matches!(name, SectionName::Other))
                .map(|s| s.0.clone())
                .collect()
        })
        .unwrap_or_default();

    let show_memory = units.iter().any(|u| u.peak_memory.is_some());

    write!(
        f,
        r#"
<table class="my-table" id="unit-table">
<thead>
<tr>
  <th></th>
  <th>Unit</th>
  <th aria-sort="descending">Total</th>
  {headers}
  {memory_header}
  <th>Features</th>
</tr>
</thead>
<tbody>
"#,
        headers = headers
            .iter()
            .map(|h| format!("<th>{}</th>", h.capitalized_name()))
            .join("\n"),
        memory_header = if show_memory {
            r#"<th title="Peak memory (RSS)">Memory</th>"#
        } else {
            ""
        },
    )?;

    for (i, (unit, aggregated_sections)) in units.iter().zip(aggregated).enumerate() {
        let UnitData {
            name,
            version,
            target,
            features,
            duration,
            peak_memory,
            ..
        } = unit;

        let section_cell = |section: Option<&SectionData>| match section {
            Some(section) => {
                let section_duration = section.duration();
                let pct = (section_duration / duration) * 100.0;
                format!(
                    r#"<td data-sort="{section_duration}">{section_duration:.1}s ({pct:.0}%)</td>"#
                )
            }
            None => "<td></td>".to_string(),
        };

        // This is a bit complex, as we assume the most general option - we can have an
        // arbitrary set of headers, and an arbitrary set of sections per unit, so we always
        // initiate the cells to be empty, and then try to find a corresponding column for which
        // we might have data.
        let mut cells: HashMap<_, _> = aggregated_sections
            .iter()
            .flat_map(|sections| sections.into_iter().map(|s| (&s.0, &s.1)))
            .collect();

        let cells = headers
            .iter()
            .map(|header| section_cell(cells.remove(header)))
            .join("\n");

        let memory = match (show_memory, *peak_memory) {
            (false, _) => String::new(),
            (true, Some(bytes)) => {
                format!(r#"<td data-sort="{bytes}">{:.1}</td>"#, HumanBytes(bytes))
            }
            (true, None) => "<td></td>".to_string(),
        };

        let features = features.join(", ");
        write!(
            f,
            r#"
<tr>
<td>{}.</td>
<td>{name} v{version}{target}</td>
<td data-sort="{duration}">{duration:.1}s</td>
{cells}
{memory}
<td>{features}</td>
</tr>
"#,
            i + 1,
        )?;
    }
    write!(f, "</tbody>\n</table>\n")?;
    Ok(())
}

/// Derives concurrency information from unit timing data.
pub fn compute_concurrency(unit_data: &[UnitData]) -> Vec<Concurrency> {
    if unit_data.is_empty() {
        return Vec::new();
    }

    // Use positions in this report as dense slots. The original unit
    // indices can be sparse when fresh units have been filtered out.
    let unit_by_index: HashMap<_, _> = unit_data
        .iter()
        .enumerate()
        .map(|(slot, unit)| (unit.i, slot))
        .collect();

    // A producer can unblock many units at the same instant. Resolve its
    // timestamps once, including the fallback when metadata was not timed.
    let count = unit_data
        .iter()
        .map(|u| u.unblocked_rmeta_units.len() + u.unblocked_units.len())
        .sum();
    let mut ready_times = HashMap::with_capacity_and_hasher(count, Default::default());
    for unit in unit_data {
        if unit.unblocked_rmeta_units.is_empty() && unit.unblocked_units.is_empty() {
            continue;
        }

        // Use the same canonical producer as the state tracker for repeated IDs.
        let producer = &unit_data[unit_by_index[&unit.i]];
        if !unit.unblocked_rmeta_units.is_empty() {
            let frontend = producer
                .sections
                .iter()
                .flatten()
                .find_map(|(name, section)| {
                    matches!(name, SectionName::Frontend).then_some(section.end)
                });
            let ready = producer.start + frontend.unwrap_or(producer.duration);
            for &id in &unit.unblocked_rmeta_units {
                assert!(ready_times.insert(id, ready).is_none());
            }
        }
        let end = producer.start + producer.duration;
        for &id in &unit.unblocked_units {
            assert!(ready_times.insert(id, end).is_none());
        }
    }

    #[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
    enum State {
        Ready,
        Start,
        End,
    }

    // Only the last state at each timestamp is reported. When a unit
    // starts as soon as it is ready, Start supersedes Ready at that time.
    let mut events =
        Vec::with_capacity(2 * unit_data.len() + ready_times.len().min(unit_data.len()));
    for unit in unit_data {
        if let Some(&ready) = ready_times.get(&unit.i)
            && ready < unit.start
        {
            events.push((ready, State::Ready, unit.i));
        }
        events.push((unit.start, State::Start, unit.i));
        events.push((unit.start + unit.duration, State::End, unit.i));
    }

    drop(ready_times);
    events.sort_by(|a, b| {
        a.0.partial_cmp(&b.0)
            .unwrap()
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });

    let mut concurrency: Vec<Concurrency> = Vec::new();
    let mut states = vec![None; unit_data.len()];
    let mut inactive = unit_by_index.len();
    let mut waiting = 0;
    let mut active = 0;

    for (t, state, unit_id) in events {
        // Each unit contributes to at most one count at a time. Remove
        // its previous contribution before recording the new state.
        let slot = unit_by_index[&unit_id];
        match states[slot].replace(state) {
            None => inactive -= 1,
            Some(State::Ready) => waiting -= 1,
            Some(State::Start) => active -= 1,
            Some(State::End) => {}
        }
        match state {
            State::Ready => waiting += 1,
            State::Start => active += 1,
            State::End => {}
        }

        let record = Concurrency {
            t,
            active,
            waiting,
            inactive,
        };

        if let Some(last) = concurrency.last_mut()
            && last.t == t
        {
            // We don't want to draw long vertical lines at the same timestamp,
            // so we keep only the latest state.
            *last = record;
        } else {
            concurrency.push(record);
        }
    }

    concurrency
}

/// Aggregates section timing information from individual compilation sections.
///
/// We can have a bunch of situations here.
///
/// - `-Zsection-timings` is enabled, and we received some custom sections,
///   in which case we use them to determine the headers.
/// - We have at least one rmeta time, so we hard-code Frontend and Codegen headers.
/// - We only have total durations, so we don't add any additional headers.
pub fn aggregate_sections(
    sections: IndexMap<String, CompilationSection>,
    end: f64,
    rmeta_time: Option<f64>,
) -> Option<Vec<(SectionName, SectionData)>> {
    if let Some((_, last)) = sections.last() {
        // Only the final named section keeps its recorded end. A gap
        // after it is drawn as a separate "Other" section.
        let last_end = round_to_centisecond(last.end.unwrap_or(end));
        let has_tail = last_end < end;
        let mut result = Vec::with_capacity(1 + sections.len() + usize::from(has_tail));

        // The implicit frontend and every intermediate section end at
        // the next start. Keep this boundary unrounded as in the report.
        let mut current = SectionName::Frontend;
        let mut start = 0.0;
        for (name, section) in sections {
            result.push((
                current,
                SectionData {
                    start,
                    end: section.start,
                },
            ));
            current = SectionName::Named(name);
            start = round_to_centisecond(section.start);
        }
        result.push((
            current,
            SectionData {
                start,
                end: last_end,
            },
        ));
        if has_tail {
            result.push((
                SectionName::Other,
                SectionData {
                    start: round_to_centisecond(last_end),
                    end: round_to_centisecond(end),
                },
            ));
        }
        Some(result)
    } else if let Some(rmeta) = rmeta_time {
        // We only know when the rmeta time was generated
        Some(vec![
            (
                SectionName::Frontend,
                SectionData {
                    start: 0.0,
                    end: round_to_centisecond(rmeta),
                },
            ),
            (
                SectionName::Codegen,
                SectionData {
                    start: round_to_centisecond(rmeta),
                    end: round_to_centisecond(end),
                },
            ),
        ])
    } else {
        // No section data provided. We only know the total duration.
        None
    }
}

/// Rounds seconds to 0.01s precision.
pub fn round_to_centisecond(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

static HTML_TMPL: &str = r#"
<html>
<head>
  <title>Cargo Build Timings — {ROOTS}</title>
  <meta charset="utf-8">
<style type="text/css">
:root {
  --error-text: #e80000;
  --text: #000;
  --background: #fff;
  --h1-border-bottom: #c0c0c0;
  --table-box-shadow: rgba(0, 0, 0, 0.1);
  --table-th: #d5dde5;
  --table-th-background: #1b1e24;
  --table-th-border-bottom: #9ea7af;
  --table-th-border-right: #343a45;
  --table-tr-border-top: #c1c3d1;
  --table-tr-border-bottom: #c1c3d1;
  --table-tr-odd-background: #ebebeb;
  --table-td-background: #ffffff;
  --table-td-border-right: #C1C3D1;
  --canvas-background: #f7f7f7;
  --canvas-axes: #303030;
  --canvas-grid: #e6e6e6;
  --canvas-codegen: #aa95e8;
  --canvas-link: #95e8aa;
  --canvas-other: #e895aa;
  --canvas-custom-build: #f0b165;
  --canvas-not-custom-build: #95cce8;
  --canvas-dep-line: #ddd;
  --canvas-dep-line-highlighted: #000;
  --canvas-cpu: rgba(250, 119, 0, 0.2);
}

@media (prefers-color-scheme: dark) {
  :root {
    --error-text: #e80000;
    --text: #fff;
    --background: #121212;
    --h1-border-bottom: #444;
    --table-box-shadow: rgba(255, 255, 255, 0.1);
    --table-th: #a0a0a0;
    --table-th-background: #2c2c2c;
    --table-th-border-bottom: #555;
    --table-th-border-right: #444;
    --table-tr-border-top: #333;
    --table-tr-border-bottom: #333;
    --table-tr-odd-background: #1e1e1e;
    --table-td-background: #262626;
    --table-td-border-right: #333;
    --canvas-background: #1a1a1a;
    --canvas-axes: #b0b0b0;
    --canvas-grid: #333;
    --canvas-block: #aa95e8;
    --canvas-custom-build: #f0b165;
    --canvas-not-custom-build: #95cce8;
    --canvas-dep-line: #444;
    --canvas-dep-line-highlighted: #fff;
    --canvas-cpu: rgba(250, 119, 0, 0.2);
  }
}

html {
  font-family: sans-serif;
  color: var(--text);
  background: var(--background);
}

.canvas-container {
  position: relative;
  margin-top: 5px;
  margin-bottom: 5px;
}

.canvas-container.hidden {
  display: none;
}

h1 {
  border-bottom: 1px solid var(--h1-border-bottom);
}

.graph {
  display: block;
}

.my-table {
  margin-top: 20px;
  margin-bottom: 20px;
  border-collapse: collapse;
  box-shadow: 0 5px 10px var(--table-box-shadow);
}

.my-table th {
  color: var(--table-th);
  background: var(--table-th-background);
  border-bottom: 4px solid var(--table-th-border-bottom);
  border-right: 1px solid var(--table-th-border-right);
  font-size: 18px;
  font-weight: 100;
  padding: 12px;
  text-align: left;
  vertical-align: middle;
}

.my-table th:first-child {
  border-top-left-radius: 3px;
}

.my-table th:last-child {
  border-top-right-radius: 3px;
  border-right:none;
}

.my-table tr {
  border-top: 1px solid var(--table-tr-border-top);
  border-bottom: 1px solid var(--table-tr-border-bottom);
  font-size: 16px;
  font-weight: normal;
}

.my-table tr:first-child {
  border-top:none;
}

.my-table tr:last-child {
  border-bottom:none;
}

.my-table tr:nth-child(odd) td {
  background: var(--table-tr-odd-background);
}

.my-table tr:last-child td:first-child {
  border-bottom-left-radius:3px;
}

.my-table tr:last-child td:last-child {
  border-bottom-right-radius:3px;
}

.my-table td {
  background: var(--table-td-background);
  padding: 10px;
  text-align: left;
  vertical-align: middle;
  font-weight: 300;
  font-size: 14px;
  border-right: 1px solid var(--table-td-border-right);
}

.my-table td:last-child {
  border-right: 0px;
}

.summary-table td:first-child {
  vertical-align: top;
  text-align: right;
}

#unit-table th:not(:first-child) {
  cursor: pointer;
  position: relative;
  /* Room for the sort arrows. */
  padding-right: 28px;
}

/*
 * Sort arrows:
 * an up and a down triangle drawn with borders in the text color.
 */
#unit-table th:not(:first-child)::before,
#unit-table th:not(:first-child)::after {
  content: "";
  position: absolute;
  right: 10px;
  border-left: 4px solid transparent;
  border-right: 4px solid transparent;
  opacity: 0.3;
}

#unit-table th:not(:first-child)::before {
  bottom: 50%;
  margin-bottom: 1px;
  border-bottom: 5px solid currentColor;
}

#unit-table th:not(:first-child)::after {
  top: 50%;
  margin-top: 1px;
  border-top: 5px solid currentColor;
}

#unit-table th[aria-sort="ascending"]::before,
#unit-table th[aria-sort="descending"]::after {
  opacity: 1;
}

.input-table td {
  text-align: center;
}

.error-text {
  color: var(--error-text);
}

</style>
</head>
<body>

<h1>Cargo Build Timings</h1>
See <a href="https://doc.rust-lang.org/nightly/cargo/reference/timings.html">Documentation</a>
"#;

static HTML_CANVAS: &str = r#"
<table class="input-table">
  <tr>
    <td><label for="min-unit-time">Min unit time:</label></td>
    <td title="Scale corresponds to a number of pixels per second. It is automatically initialized based on your viewport width.">
      <label for="scale">Scale:</label>
    </td>
  </tr>
  <tr>
    <td><input type="range" min="0" max="30" step="0.1" value="0" id="min-unit-time"></td>
    <!--
        The scale corresponds to some number of "pixels per second".
        Its min, max, and initial values are automatically set by JavaScript on page load,
        based on the client viewport.
    -->
    <td><input type="range" min="1" max="100" value="50" id="scale"></td>
  </tr>
  <tr>
    <td><output for="min-unit-time" id="min-unit-time-output"></output></td>
    <td><output for="scale" id="scale-output"></output></td>
    <td></td>
  </tr>
</table>

<div id="pipeline-container" class="canvas-container"></div>
<div id="timing-container" class="canvas-container"></div>
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::UnitIndex;

    fn unit(id: u64, start: f64, duration: f64) -> UnitData {
        UnitData {
            i: UnitIndex(id),
            name: String::new(),
            version: String::new(),
            mode: String::new(),
            target: String::new(),
            features: Vec::new(),
            start,
            duration,
            peak_memory: None,
            unblocked_units: Vec::new(),
            unblocked_rmeta_units: Vec::new(),
            sections: None,
        }
    }

    #[test]
    fn section_boundaries_keep_the_next_start_and_the_rounded_tail() {
        let sections = [("codegen", 0.123, Some(0.6)), ("link", 0.789, Some(1.234))]
            .into_iter()
            .map(|(name, start, end)| (name.to_owned(), CompilationSection { start, end }))
            .collect();
        let result = aggregate_sections(sections, 1.5, None).unwrap();
        assert_eq!(result.len(), 4);
        assert!(matches!(result[0].0, SectionName::Frontend));
        assert!(matches!(&result[1].0, SectionName::Named(s) if s == "codegen"));
        assert!(matches!(&result[2].0, SectionName::Named(s) if s == "link"));
        assert!(matches!(result[3].0, SectionName::Other));
        let times: Vec<_> = result.iter().map(|(_, s)| (s.start, s.end)).collect();
        assert_eq!(
            times,
            [(0.0, 0.123), (0.12, 0.789), (0.79, 1.23), (1.23, 1.5)]
        );
    }

    #[test]
    fn sparse_units_count_metadata_waits_and_simultaneous_events() {
        let mut producer = unit(91, 0.0, 4.0);
        let check = unit(u64::MAX, 5.0, 0.0);
        let link = unit(7, 3.0, 2.0);
        producer.unblocked_rmeta_units.push(check.i);
        producer.unblocked_units.push(link.i);
        producer.sections = Some(vec![(
            SectionName::Frontend,
            SectionData {
                start: 0.0,
                end: 2.0,
            },
        )]);

        let samples: Vec<_> = compute_concurrency(&[check, producer, link])
            .into_iter()
            .map(|c| (c.t, c.active, c.waiting, c.inactive))
            .collect();
        assert_eq!(
            samples,
            [
                (0.0, 1, 0, 2),
                (2.0, 1, 1, 1),
                (3.0, 2, 1, 0),
                (4.0, 1, 1, 0),
                (5.0, 0, 0, 0),
            ]
        );
    }

    #[test]
    fn metadata_fanout_uses_the_end_when_no_frontend_was_timed() {
        let mut producer = unit(41, 1.0, 3.0);
        producer.unblocked_rmeta_units = vec![UnitIndex(1), UnitIndex(8)];
        producer.unblocked_units = vec![UnitIndex(9)];
        let samples: Vec<_> = compute_concurrency(&[
            producer,
            unit(1, 5.0, 2.0),
            unit(8, 6.0, 1.0),
            unit(9, 4.0, 1.0),
        ])
        .into_iter()
        .map(|c| (c.t, c.active, c.waiting, c.inactive))
        .collect();
        assert_eq!(
            samples,
            [
                (1.0, 1, 0, 3),
                (4.0, 1, 2, 0),
                (5.0, 1, 1, 0),
                (6.0, 2, 0, 0),
                (7.0, 0, 0, 0),
            ]
        );
    }
}

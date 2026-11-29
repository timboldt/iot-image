use crate::svg_common;
use chrono::{Local, NaiveDate};
use serde::Deserialize;

// FRED API response structures
#[derive(Debug, Deserialize)]
pub struct FredResponse {
    pub observations: Vec<FredObservation>,
}

#[derive(Debug, Deserialize)]
pub struct FredObservation {
    pub date: String,
    pub value: String,
}

#[derive(Debug)]
pub struct SeriesData {
    pub name: String,
    pub points: Vec<DataPoint>,
}

#[derive(Debug, Clone)]
pub struct DataPoint {
    pub date: String,
    pub value: f64,
}

#[derive(Debug)]
pub struct FredData {
    pub vix: SeriesData,
    /// Latest VIX / VIX3M; above 1.0 the volatility term structure is inverted.
    /// `None` if the VIX3M fetch failed or shares no date with VIX.
    pub vix_term_ratio: Option<f64>,
    /// Latest S&P 500 close relative to its high in the window (e.g. -0.042).
    pub sp500_drawdown: Option<f64>,
    pub credit_quality: CreditQualityData,
    pub credit_spread: SeriesData,
    pub rates: RatesData,
    pub end_date: String,
    pub duration: usize,
}

/// CCC and BB option-adjusted spreads on shared dates, windowed to the chart.
///
/// BB (the strongest junk tier) moves with broad risk appetite; CCC (the
/// weakest) moves with expected defaults. Classifying each leg separately
/// separates "weak credits deteriorating" (CCC only) from "broad risk-off"
/// (BB only) and "systemic stress" (both).
#[derive(Debug, Default)]
pub struct CreditQualityData {
    pub ccc: Vec<DataPoint>,
    pub bb: Vec<DataPoint>,
    /// Per-point trend of each leg, parallel to `ccc` and `bb`.
    pub ccc_trends: Vec<LegTrend>,
    pub bb_trends: Vec<LegTrend>,
    /// Latest fractional change of each leg over `LEG_LOOKBACK_OBS`.
    pub ccc_change: Option<f64>,
    pub bb_change: Option<f64>,
}

impl CreditQualityData {
    fn latest_ccc_trend(&self) -> LegTrend {
        classify_leg_change(self.ccc_change)
    }

    fn latest_bb_trend(&self) -> LegTrend {
        classify_leg_change(self.bb_change)
    }
}

/// Direction of one spread over the lookback.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum LegTrend {
    WideningFast,
    Widening,
    #[default]
    Steady,
}

/// ~3 years: long enough to show a full credit cycle, and about as far back
/// as FRED serves the ICE BofA spread series.
const DEFAULT_DURATION_DAYS: usize = 3 * 365;

/// ~3 months of trading days.
const LEG_LOOKBACK_OBS: usize = 60;
/// Calendar days fetched ahead of the window so the first plotted point has a
/// full lookback behind it.
const LEG_WARMUP_DAYS: usize = 100;
// Checked on 2023-11..2026-11 (all the ICE BofA history FRED serves): each
// leg rose 10%+ over 60 observations on about 20-25% of days and 20%+ on
// about 10%, the latter covering Aug 2024 (BB), Apr-May 2025 (both) and
// Oct-Nov 2026 (both).
const LEG_WIDENING: f64 = 0.10;
const LEG_WIDENING_FAST: f64 = 0.20;

fn classify_leg_change(change: Option<f64>) -> LegTrend {
    match change {
        Some(c) if c >= LEG_WIDENING_FAST => LegTrend::WideningFast,
        Some(c) if c >= LEG_WIDENING => LegTrend::Widening,
        _ => LegTrend::Steady,
    }
}

/// Fractional change of each point against the one `lookback` samples earlier.
fn lookback_changes(values: &[f64], lookback: usize) -> Vec<Option<f64>> {
    (0..values.len())
        .map(|i| {
            let prev = values[i.checked_sub(lookback)?];
            let change = values[i] / prev - 1.0;
            change.is_finite().then_some(change)
        })
        .collect()
}

/// Inner-joins two series on date, preserving chronological order.
fn join_on_date(a: &[DataPoint], b: &[DataPoint]) -> Vec<(DataPoint, DataPoint)> {
    let b_map = build_date_map(b);
    a.iter()
        .filter_map(|p| {
            b_map.get(&p.date).map(|&v| {
                (
                    p.clone(),
                    DataPoint {
                        date: p.date.clone(),
                        value: v,
                    },
                )
            })
        })
        .collect()
}

/// Builds the windowed CCC/BB panel data. `ccc` and `bb` should include
/// `LEG_WARMUP_DAYS` of history before `chart_start`.
fn build_credit_quality(
    ccc: &[DataPoint],
    bb: &[DataPoint],
    chart_start: NaiveDate,
) -> CreditQualityData {
    let joined = join_on_date(ccc, bb);
    let ccc_values: Vec<f64> = joined.iter().map(|(c, _)| c.value).collect();
    let bb_values: Vec<f64> = joined.iter().map(|(_, b)| b.value).collect();
    let ccc_changes = lookback_changes(&ccc_values, LEG_LOOKBACK_OBS);
    let bb_changes = lookback_changes(&bb_values, LEG_LOOKBACK_OBS);

    let mut out = CreditQualityData {
        ccc_change: ccc_changes.last().copied().flatten(),
        bb_change: bb_changes.last().copied().flatten(),
        ..Default::default()
    };
    for (((c, b), cc), bc) in joined.into_iter().zip(ccc_changes).zip(bb_changes) {
        let in_window = NaiveDate::parse_from_str(&c.date, "%Y-%m-%d")
            .map(|d| d >= chart_start)
            .unwrap_or(true);
        if in_window {
            out.ccc.push(c);
            out.bb.push(b);
            out.ccc_trends.push(classify_leg_change(cc));
            out.bb_trends.push(classify_leg_change(bc));
        }
    }
    out
}

/// Latest-date ratio of two series that share that date.
fn latest_ratio(num: &[DataPoint], den: &[DataPoint]) -> Option<f64> {
    let (n, d) = join_on_date(num, den).pop()?;
    (d.value > 0.0).then(|| n.value / d.value)
}

fn drawdown_from_high(points: &[DataPoint]) -> Option<f64> {
    let last = points.last()?.value;
    let (_, high) = data_bounds(points);
    (high > 0.0).then(|| last / high - 1.0)
}

fn build_date_map(points: &[DataPoint]) -> std::collections::HashMap<String, f64> {
    points.iter().map(|p| (p.date.clone(), p.value)).collect()
}

/// 10-year and 3-month constant-maturity Treasury yields on shared dates,
/// windowed to the chart. Their difference is FRED's `T10Y3M`.
#[derive(Debug, Default)]
pub struct RatesData {
    pub ten_year: Vec<DataPoint>,
    pub three_month: Vec<DataPoint>,
    /// Per-point state of the 3M leg, parallel to the yields.
    pub cut_trends: Vec<CutTrend>,
    /// Latest change of each leg over `LEG_LOOKBACK_OBS`, in basis points.
    pub ten_year_change_bp: Option<f64>,
    pub three_month_change_bp: Option<f64>,
}

/// Whether the 3-month yield is falling, i.e. the market pricing Fed cuts.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum CutTrend {
    CutsFast,
    Cuts,
    #[default]
    Steady,
}

// Checked on DGS3MO 1981-2026: a 100bp+ fall over 60 observations (~6% of
// days) flagged 1987, 1989-91, 1998, 2001, 2007-08 and 2020; a 50bp+ fall
// adds orderly easing such as 2019 and late 2024. The 10Y leg is not banded:
// its large falls (1995, 2010-11, 2023) were growth scares, not crises.
const CUTS_BP: f64 = -50.0;
const CUTS_FAST_BP: f64 = -100.0;

fn classify_cut_change(change_bp: Option<f64>) -> CutTrend {
    match change_bp {
        Some(c) if c <= CUTS_FAST_BP => CutTrend::CutsFast,
        Some(c) if c <= CUTS_BP => CutTrend::Cuts,
        _ => CutTrend::Steady,
    }
}

/// Change of each point against the one `lookback` samples earlier, in basis
/// points (yields are in percent). Absolute, not relative: the 3M yield sat
/// near zero in 2020-21, where a percentage change is meaningless.
fn lookback_diffs_bp(values: &[f64], lookback: usize) -> Vec<Option<f64>> {
    (0..values.len())
        .map(|i| Some((values[i] - values[i.checked_sub(lookback)?]) * 100.0))
        .collect()
}

/// Builds the windowed yields panel data. `ten_year` and `three_month` should
/// include `LEG_WARMUP_DAYS` of history before `chart_start`.
fn build_rates(
    ten_year: &[DataPoint],
    three_month: &[DataPoint],
    chart_start: NaiveDate,
) -> RatesData {
    let joined = join_on_date(ten_year, three_month);
    let ten: Vec<f64> = joined.iter().map(|(t, _)| t.value).collect();
    let three: Vec<f64> = joined.iter().map(|(_, m)| m.value).collect();
    let ten_changes = lookback_diffs_bp(&ten, LEG_LOOKBACK_OBS);
    let three_changes = lookback_diffs_bp(&three, LEG_LOOKBACK_OBS);

    let mut out = RatesData {
        ten_year_change_bp: ten_changes.last().copied().flatten(),
        three_month_change_bp: three_changes.last().copied().flatten(),
        ..Default::default()
    };
    for ((t, m), change) in joined.into_iter().zip(three_changes) {
        let in_window = NaiveDate::parse_from_str(&t.date, "%Y-%m-%d")
            .map(|d| d >= chart_start)
            .unwrap_or(true);
        if in_window {
            out.ten_year.push(t);
            out.three_month.push(m);
            out.cut_trends.push(classify_cut_change(change));
        }
    }
    out
}

async fn fetch_series(
    api_key: &str,
    series_id: &str,
    end_date: NaiveDate,
    days: usize,
) -> Result<Vec<DataPoint>, Box<dyn std::error::Error>> {
    // Always a calendar range: a `limit=N` query returns N observations, and
    // series with different trading calendars would then span different
    // periods, putting the panels out of step with one another.
    let start_date = end_date - chrono::Duration::days(days as i64);
    let url = format!(
        "https://api.stlouisfed.org/fred/series/observations?series_id={}&api_key={}&file_type=json&observation_start={}&observation_end={}&sort_order=desc",
        series_id,
        api_key,
        start_date.format("%Y-%m-%d"),
        end_date.format("%Y-%m-%d")
    );

    let client = reqwest::Client::new();
    let response = client.get(&url).send().await?;
    let fred_response: FredResponse = response.json().await?;

    let mut points: Vec<DataPoint> = fred_response
        .observations
        .iter()
        .filter_map(|obs| {
            // Skip missing values (marked as "." in FRED)
            if obs.value == "." {
                return None;
            }
            let value = obs.value.parse::<f64>().ok()?;
            Some(DataPoint {
                date: obs.date.clone(),
                value,
            })
        })
        .collect();

    // FRED returns newest first when using sort_order=desc, so reverse for chronological order
    points.reverse();
    Ok(points)
}

/// Fetches economic data from FRED API
///
/// # Arguments
/// * `api_key` - FRED API key (get one free at https://fred.stlouisfed.org/docs/api/api_key.html)
/// * `end_date` - Optional end date in YYYYMMDD format (defaults to today)
/// * `duration` - Optional duration in days (defaults to `DEFAULT_DURATION_DAYS`)
///
/// # Returns
/// Result containing FredData on success, or error message on failure
pub async fn fetch_fred(
    api_key: &str,
    end_date: Option<&str>,
    duration: Option<usize>,
) -> Result<FredData, Box<dyn std::error::Error>> {
    let duration = duration.unwrap_or(DEFAULT_DURATION_DAYS);

    let chart_end_date = match end_date {
        Some(date_str) => NaiveDate::parse_from_str(date_str, "%Y%m%d")
            .map_err(|e| format!("Invalid date format. Use YYYYMMDD: {}", e))?,
        None => Local::now().date_naive(),
    };
    let display_end_date = chart_end_date.format("%Y%m%d").to_string();
    let chart_start_date = chart_end_date - chrono::Duration::days(duration as i64);

    let vix = fetch_series(api_key, "VIXCLS", chart_end_date, duration).await?;
    let sp500 = fetch_series(api_key, "SP500", chart_end_date, duration).await?;
    // Optional: the term-structure label is dropped rather than failing the page.
    let vix3m = fetch_series(api_key, "VXVCLS", chart_end_date, duration)
        .await
        .unwrap_or_default();
    let credit_spread = fetch_series(api_key, "BAMLH0A0HYM2", chart_end_date, duration).await?;
    let ccc = fetch_series(
        api_key,
        "BAMLH0A3HYC",
        chart_end_date,
        duration + LEG_WARMUP_DAYS,
    )
    .await?;
    let bb = fetch_series(
        api_key,
        "BAMLH0A1HYBB",
        chart_end_date,
        duration + LEG_WARMUP_DAYS,
    )
    .await?;
    let credit_quality = build_credit_quality(&ccc, &bb, chart_start_date);
    let vix_term_ratio = latest_ratio(&vix, &vix3m);
    let sp500_drawdown = drawdown_from_high(&sp500);
    let dgs10 = fetch_series(api_key, "DGS10", chart_end_date, duration + LEG_WARMUP_DAYS).await?;
    let dgs3mo = fetch_series(
        api_key,
        "DGS3MO",
        chart_end_date,
        duration + LEG_WARMUP_DAYS,
    )
    .await?;
    let rates = build_rates(&dgs10, &dgs3mo, chart_start_date);

    Ok(FredData {
        vix: SeriesData {
            name: "VIX Fear Gauge".to_string(),
            points: vix,
        },
        vix_term_ratio,
        sp500_drawdown,
        credit_quality,
        credit_spread: SeriesData {
            name: "High Yield Spreads".to_string(),
            points: credit_spread,
        },
        rates,
        end_date: display_end_date,
        duration,
    })
}

/// Generates an SVG display of economic data
///
/// # Arguments
/// * `fred` - The FRED economic data to display
/// * `battery_pct` - Optional battery percentage to display
///
/// # Returns
/// A String containing the SVG markup
pub fn generate_fred_svg(fred: &FredData, battery_pct: Option<u8>) -> String {
    let width = 800;
    let height = 480;
    let mut svg = String::new();

    svg.push_str(&format!(
        r#"<svg viewBox="0 0 {} {}" xmlns="http://www.w3.org/2000/svg">"#,
        width, height
    ));

    // Define gradient for battery bar
    svg.push_str(r#"<defs>"#);
    svg.push_str(svg_common::BATTERY_GRADIENT_DEF);
    svg.push_str(r#"</defs>"#);

    // Background
    svg.push_str(&format!(
        r#"<rect width="{}" height="{}" fill="white"/>"#,
        width, height
    ));

    // Title
    svg.push_str(&format!(
        r#"<text x="{}" y="20" text-anchor="middle" font-size="22" font-weight="bold" fill="black">Market Crash Monitor</text>"#,
        width / 2
    ));

    // Timeframe indicator (top right)
    let end_date = NaiveDate::parse_from_str(&fred.end_date, "%Y%m%d")
        .unwrap_or_else(|_| Local::now().date_naive());
    let start_date = end_date - chrono::Duration::days(fred.duration as i64);
    let span = TimeSpan {
        start: start_date,
        end: end_date,
    };
    let timeframe = format!(
        "{} to {} ({} days)",
        start_date.format("%b %d, %Y"),
        end_date.format("%b %d, %Y"),
        fred.duration
    );
    svg.push_str(&format!(
        r#"<text x="{}" y="20" text-anchor="end" font-size="12" fill="black">{}</text>"#,
        width - 10,
        timeframe
    ));

    // Create 2x2 grid of charts (leaving room for header and footer)
    let chart_width = 380;
    let chart_height = 200;
    let positions = [
        (10, 35),   // Top-left (CCC vs BB)
        (410, 35),  // Top-right (VIX + S&P drawdown)
        (10, 245),  // Bottom-left (Credit Spreads)
        (410, 245), // Bottom-right (Yield Curve)
    ];

    // Generate charts
    svg.push_str(&generate_credit_quality_chart(
        &fred.credit_quality,
        positions[0].0,
        positions[0].1,
        chart_width,
        chart_height,
        span,
    ));
    svg.push_str(&generate_vix_chart(
        fred,
        positions[1].0,
        positions[1].1,
        chart_width,
        chart_height,
        span,
    ));
    svg.push_str(&generate_credit_spread_chart(
        &fred.credit_spread,
        positions[2].0,
        positions[2].1,
        chart_width,
        chart_height,
        span,
    ));
    svg.push_str(&generate_yield_curve_chart(
        fred,
        positions[3].0,
        positions[3].1,
        chart_width,
        chart_height,
        span,
    ));

    // Footer with last updated and battery bar
    let footer_y = height - 10;

    svg.push_str(&svg_common::last_updated_text(
        10.0,
        footer_y as f64,
        "start",
    ));

    // Battery bar (if provided)
    let pct = battery_pct.unwrap_or(50);
    let battery_x = (width - 110) as f64;
    let battery_y = (footer_y - 10) as f64;

    svg.push_str(&svg_common::battery_label_svg(
        battery_x - 5.0,
        footer_y as f64,
        "end",
        12,
    ));
    svg.push_str(&svg_common::battery_bar_svg(
        battery_x,
        battery_y,
        pct,
        2.0,
        "batteryClip",
    ));

    svg.push_str("</svg>");
    svg
}

/// VIX area chart, with the S&P drawdown and VIX term structure as labels.
fn generate_vix_chart(
    fred: &FredData,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    span: TimeSpan,
) -> String {
    let series = &fred.vix;
    let term_ratio = fred.vix_term_ratio;
    let sp500_drawdown = fred.sp500_drawdown;
    let mut svg = String::new();

    // Chart border
    svg.push_str(&format!(
        r#"<rect x="{}" y="{}" width="{}" height="{}" fill="white" stroke="black" stroke-width="2"/>"#,
        x, y, width, height
    ));

    // Title and current value
    if let Some(last) = series.points.last() {
        svg.push_str(&format!(
            r#"<text x="{}" y="{}" text-anchor="start" font-size="16" font-weight="bold" fill="black">{}</text>"#,
            x + 5,
            y + 20,
            svg_common::escape_xml(&series.name)
        ));

        svg.push_str(&format!(
            r#"<text x="{}" y="{}" text-anchor="end" font-size="14" fill="black">{:.1}</text>"#,
            x + width - 5,
            y + 20,
            last.value
        ));
    }

    if series.points.is_empty() {
        return svg;
    }

    // VIX regime thresholds
    let calm_threshold = 20.0;
    let fear_threshold = 40.0;

    // Pad the range so both regime thresholds stay on screen.
    let (data_min, data_max) = data_bounds(&series.points);
    let frame = ChartFrame::new(
        span,
        x,
        y,
        width,
        height,
        data_min.min(calm_threshold),
        data_max.max(fear_threshold),
    );

    // Gradient: green (bottom/low VIX) → orange (mid) → red (top/high VIX).
    // Standard Cartesian: y1="100%"=bottom=frame.min, y2="0%"=top=frame.max
    let gradient_id = format!("vixGradient_{}_{}", x, y);
    svg.push_str(&gradient_def(
        &gradient_id,
        &[
            (0.0, "green"),
            (frame.pct(calm_threshold), "orange"),
            (frame.pct(fear_threshold), "red"),
            (100.0, "red"),
        ],
    ));

    // Standard orientation: high VIX spikes up into the red zone.
    draw_area_series(
        &mut svg,
        &series.points,
        &frame,
        &format!("url(#{})", gradient_id),
    );

    // The frame is padded to contain both thresholds, so both always render.
    for (threshold, color) in [(calm_threshold, "green"), (fear_threshold, "red")] {
        svg.push_str(&frame.threshold_line(threshold, color));
    }

    // Footer row: S&P drawdown (left) and VIX term structure (right).
    let footer_y = y + height - 6;
    if let Some(dd) = sp500_drawdown {
        // Text uses only solid panel inks: off-palette colours are dithered
        // into a faint, fuzzy mix of dots.
        let color = if dd <= -0.20 { "red" } else { "black" };
        svg.push_str(&format!(
            r#"<text x="{}" y="{}" text-anchor="start" font-size="12" font-weight="bold" fill="{}">S&amp;P {:+.1}% off high</text>"#,
            x + 5, footer_y, color, dd * 100.0
        ));
    }
    if let Some(ratio) = term_ratio {
        // Above 1.0, near-term protection costs more than 3-month: acute stress.
        let color = if ratio > 1.0 { "red" } else { "black" };
        svg.push_str(&format!(
            r#"<text x="{}" y="{}" text-anchor="end" font-size="12" font-weight="bold" fill="{}">VIX/VIX3M {:.2}</text>"#,
            x + width - 5, footer_y, color, ratio
        ));
    }

    svg
}

/// CCC (top) and BB (bottom) in two stacked strips on a shared time axis, each
/// scaled to its own range so its moves use the full strip height. Each
/// strip's background shows that leg's change over `LEG_LOOKBACK_OBS`; reading
/// the two together gives the regime named in the title row.
fn generate_credit_quality_chart(
    data: &CreditQualityData,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    span: TimeSpan,
) -> String {
    let mut svg = String::new();

    svg.push_str(&format!(
        r#"<rect x="{}" y="{}" width="{}" height="{}" fill="white" stroke="black" stroke-width="2"/>"#,
        x, y, width, height
    ));
    svg.push_str(&format!(
        r#"<text x="{}" y="{}" text-anchor="start" font-size="16" font-weight="bold" fill="black">CCC vs BB Spreads</text>"#,
        x + 5,
        y + 20
    ));

    let (Some(ccc_last), Some(bb_last)) = (data.ccc.last(), data.bb.last()) else {
        return svg;
    };

    let ccc_up = data.latest_ccc_trend() != LegTrend::Steady;
    let bb_up = data.latest_bb_trend() != LegTrend::Steady;
    let (signal_text, signal_color) = match (ccc_up, bb_up) {
        (true, true) => ("Both Widening", "red"),
        (true, false) => ("CCC Widening", "black"),
        (false, true) => ("BB Widening", "black"),
        (false, false) => ("Calm", "black"),
    };
    svg.push_str(&format!(
        r#"<text x="{}" y="{}" text-anchor="end" font-size="13" font-weight="bold" fill="{}">{}</text>"#,
        x + width - 5,
        y + 20,
        signal_color,
        signal_text
    ));

    let outer = ChartFrame::new(span, x, y, width, height, 0.0, 1.0);
    let strip_gap = 4;
    let strip_h = (outer.h - strip_gap) / 2;
    for (row, name, points, trends, color) in [
        (0, "CCC", &data.ccc, &data.ccc_trends, "red"),
        (1, "BB", &data.bb, &data.bb_trends, "black"),
    ] {
        let (lo, hi) = data_bounds(points);
        let pad = ((hi - lo) * 0.08).max(0.05);
        let frame = ChartFrame {
            y: outer.y + row * (strip_h + strip_gap),
            h: strip_h,
            min: lo - pad,
            max: hi + pad,
            ..outer
        };

        let clip_id = format!("cqClip_{}_{}_{}", x, y, row);
        svg.push_str(&format!(
            r#"<defs><clipPath id="{}"><rect x="{}" y="{}" width="{}" height="{}"/></clipPath></defs>"#,
            clip_id, frame.x, frame.y, frame.w, frame.h
        ));
        let band_colors: Vec<&str> = trends
            .iter()
            .map(|t| match t {
                LegTrend::WideningFast => "#ffbbbb",
                LegTrend::Widening => "#ffeebb",
                LegTrend::Steady => "none",
            })
            .collect();
        draw_bands(&mut svg, &frame, points, &band_colors, &clip_id);

        if points.len() > 1 {
            svg.push_str(&format!(
                r#"<path d="{}" fill="none" stroke="{}" stroke-width="2" clip-path="url(#{})"/>"#,
                frame.polyline(points),
                color,
                clip_id
            ));
        }
        svg.push_str(&format!(
            r#"<rect x="{}" y="{}" width="{}" height="{}" fill="none" stroke="black" stroke-width="1"/>"#,
            frame.x, frame.y, frame.w, frame.h
        ));
        // Min/max labels, with the strip's name between them on the axis.
        svg.push_str(&format!(
            r#"<text x="{lx}" y="{ty}" text-anchor="end" font-size="10" fill="black">{hi:.1}%</text><text x="{lx}" y="{my}" text-anchor="end" font-size="11" font-weight="bold" fill="black">{name}</text><text x="{lx}" y="{by}" text-anchor="end" font-size="10" fill="black">{lo:.1}%</text>"#,
            lx = frame.x - 3,
            ty = frame.y + 9,
            my = frame.y + frame.h / 2 + 4,
            by = frame.bottom(),
            name = name,
            hi = hi,
            lo = lo,
        ));
    }

    // Footer row: each leg's level and lookback change, both left-anchored
    // (resvg under-measured the bold right-anchored version, which overran
    // the panel edge).
    let pct = |c: Option<f64>| {
        c.map(|c| format!("{:+.0}%", c * 100.0))
            .unwrap_or_else(|| "n/a".to_string())
    };
    let footer_y = y + height - 6;
    for (col, name, last, change) in [
        (0, "CCC", ccc_last, data.ccc_change),
        (1, "BB", bb_last, data.bb_change),
    ] {
        svg.push_str(&format!(
            r#"<text x="{}" y="{}" text-anchor="start" font-size="12" font-weight="bold" fill="black">{} {:.2}% (60d {})</text>"#,
            x + 5 + col * (width / 2),
            footer_y,
            name,
            last.value,
            pct(change)
        ));
    }

    svg
}

/// Full-height background bands, one colour per sample of `points` (which
/// supplies the dates); runs of the same colour are merged into a single rect,
/// and runs coloured `"none"` are left as the white background.
fn draw_bands(
    svg: &mut String,
    frame: &ChartFrame,
    points: &[DataPoint],
    colors: &[&str],
    clip_id: &str,
) {
    let n = colors.len().min(points.len());
    if n < 2 {
        return;
    }
    let mut start = 0;
    for i in 1..=n {
        if i == n || colors[i] != colors[start] {
            let bx = frame.px(&points[start].date);
            let end = if i < n { i } else { n - 1 };
            let bw = (frame.px(&points[end].date) - bx).max(1);
            if colors[start] != "none" {
                svg.push_str(&format!(
                r#"<rect x="{}" y="{}" width="{}" height="{}" fill="{}" clip-path="url(#{})"/>"#,
                bx, frame.y, bw, frame.h, colors[start], clip_id
            ));
            }
            start = i;
        }
    }
}

fn generate_credit_spread_chart(
    series: &SeriesData,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    span: TimeSpan,
) -> String {
    let mut svg = String::new();

    // Chart border
    svg.push_str(&format!(
        r#"<rect x="{}" y="{}" width="{}" height="{}" fill="white" stroke="black" stroke-width="2"/>"#,
        x, y, width, height
    ));

    // Title and current value
    if let Some(last) = series.points.last() {
        svg.push_str(&format!(
            r#"<text x="{}" y="{}" text-anchor="start" font-size="16" font-weight="bold" fill="black">{}</text>"#,
            x + 5,
            y + 20,
            svg_common::escape_xml(&series.name)
        ));

        svg.push_str(&format!(
            r#"<text x="{}" y="{}" text-anchor="end" font-size="14" fill="black">{:.2}%</text>"#,
            x + width - 5,
            y + 20,
            last.value
        ));
    }

    if series.points.is_empty() {
        return svg;
    }

    // High yield spread regime thresholds
    let normal_threshold = 3.0;
    let stress_threshold = 4.0;

    // Pad the range so both regime thresholds stay on screen.
    let (data_min, data_max) = data_bounds(&series.points);
    let frame = ChartFrame::new(
        span,
        x,
        y,
        width,
        height,
        data_min.min(normal_threshold),
        data_max.max(stress_threshold),
    );

    // Gradient: green up to the normal threshold, then orange into red.
    let gradient_id = format!("creditGradient_{}_{}", x, y);
    svg.push_str(&gradient_def(
        &gradient_id,
        &[
            (0.0, "green"),
            (frame.pct(normal_threshold), "green"),
            (frame.pct(stress_threshold), "orange"),
            (100.0, "red"),
        ],
    ));

    // Standard orientation: high spreads spike up into the red zone.
    draw_area_series(
        &mut svg,
        &series.points,
        &frame,
        &format!("url(#{})", gradient_id),
    );

    // The frame is padded to contain both thresholds, so both always render.
    for (threshold, color) in [(normal_threshold, "green"), (stress_threshold, "red")] {
        svg.push_str(&frame.threshold_line(threshold, color));
    }

    svg
}

/// 10Y and 3M yields on one shared axis. The gap between the lines is the
/// 10Y-3M spread; where 3M sits above 10Y the curve is inverted, and that
/// area is shaded grey. Background bands mark the 3M leg falling — the market
/// pricing Fed cuts — which is what turned past inversions into crises.
fn generate_yield_curve_chart(
    fred: &FredData,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    span: TimeSpan,
) -> String {
    let rates = &fred.rates;
    let mut svg = String::new();

    svg.push_str(&format!(
        r#"<rect x="{}" y="{}" width="{}" height="{}" fill="white" stroke="black" stroke-width="2"/>"#,
        x, y, width, height
    ));
    svg.push_str(&format!(
        r#"<text x="{}" y="{}" text-anchor="start" font-size="16" font-weight="bold" fill="black">10Y vs 3M Yields</text>"#,
        x + 5,
        y + 20
    ));

    let (Some(ten_last), Some(three_last)) = (rates.ten_year.last(), rates.three_month.last())
    else {
        return svg;
    };

    let (signal_text, signal_color) = match classify_cut_change(rates.three_month_change_bp) {
        CutTrend::CutsFast => ("3M Falling Fast", "red"),
        CutTrend::Cuts => ("3M Falling", "black"),
        CutTrend::Steady if three_last.value > ten_last.value => ("Inverted", "black"),
        CutTrend::Steady => ("Normal", "black"),
    };
    svg.push_str(&format!(
        r#"<text x="{}" y="{}" text-anchor="end" font-size="13" font-weight="bold" fill="{}">{}</text>"#,
        x + width - 5,
        y + 20,
        signal_color,
        signal_text
    ));

    let (ten_lo, ten_hi) = data_bounds(&rates.ten_year);
    let (three_lo, three_hi) = data_bounds(&rates.three_month);
    let (lo, hi) = (ten_lo.min(three_lo), ten_hi.max(three_hi));
    let pad = ((hi - lo) * 0.08).max(0.1);
    let frame = ChartFrame::new(span, x, y, width, height, lo - pad, hi + pad);

    let clip_id = format!("ycClip_{}_{}", x, y);
    svg.push_str(&format!(
        r#"<defs><clipPath id="{}"><rect x="{}" y="{}" width="{}" height="{}"/></clipPath></defs>"#,
        clip_id, frame.x, frame.y, frame.w, frame.h
    ));

    let band_colors: Vec<&str> = rates
        .cut_trends
        .iter()
        .map(|t| match t {
            CutTrend::CutsFast => "#ffbbbb",
            CutTrend::Cuts => "#ffeebb",
            CutTrend::Steady => "none",
        })
        .collect();
    draw_bands(&mut svg, &frame, &rates.ten_year, &band_colors, &clip_id);

    if rates.ten_year.len() > 1 {
        // Inversion: the area under the 3M line, clipped to the area above
        // the 10Y line, is exactly where 3M > 10Y.
        let closed = |points: &[DataPoint], edge_y: i32| {
            let mut d = format!("M {} {}", frame.px(&points[0].date), edge_y);
            for p in points {
                d.push_str(&format!(" L {} {}", frame.px(&p.date), frame.py(p.value)));
            }
            d.push_str(&format!(
                " L {} {} Z",
                frame.px(&points[points.len() - 1].date),
                edge_y
            ));
            d
        };
        let inv_id = format!("ycInv_{}_{}", x, y);
        svg.push_str(&format!(
            r#"<defs><clipPath id="{}"><path d="{}"/></clipPath></defs><path d="{}" fill="black" fill-opacity="0.3" clip-path="url(#{})"/>"#,
            inv_id,
            closed(&rates.ten_year, frame.y),
            closed(&rates.three_month, frame.bottom()),
            inv_id
        ));

        svg.push_str(&format!(
            r#"<path d="{}" fill="none" stroke="black" stroke-width="2" clip-path="url(#{})"/><path d="{}" fill="none" stroke="blue" stroke-width="2" clip-path="url(#{})"/>"#,
            frame.polyline(&rates.ten_year),
            clip_id,
            frame.polyline(&rates.three_month),
            clip_id
        ));

        // Name each line at its right end: the higher one above, the lower below.
        let (upper, lower) = if ten_last.value >= three_last.value {
            (("10Y", ten_last), ("3M", three_last))
        } else {
            (("3M", three_last), ("10Y", ten_last))
        };
        for ((name, point), dy) in [(upper, -5), (lower, 13)] {
            let ly = (frame.py(point.value) + dy).clamp(frame.y + 10, frame.bottom() - 2);
            svg.push_str(&format!(
                r#"<text x="{}" y="{}" text-anchor="end" font-size="11" font-weight="bold" fill="black" stroke="white" stroke-width="3" paint-order="stroke">{}</text>"#,
                frame.x + frame.w - 3,
                ly,
                name
            ));
        }
    }

    svg.push_str(&frame.axis_labels(3, |v| format!("{:.1}%", v)));
    svg.push_str(&format!(
        r#"<rect x="{}" y="{}" width="{}" height="{}" fill="none" stroke="black" stroke-width="1"/>"#,
        frame.x, frame.y, frame.w, frame.h
    ));

    // Footer row: each leg's level and lookback change (left-anchored; see
    // the credit panel for why).
    let bp = |c: Option<f64>| {
        c.map(|c| format!("{:+.0}bp", c))
            .unwrap_or_else(|| "n/a".to_string())
    };
    let footer_y = y + height - 6;
    for (col, name, last, change) in [
        (0, "10Y", ten_last, rates.ten_year_change_bp),
        (1, "3M", three_last, rates.three_month_change_bp),
    ] {
        svg.push_str(&format!(
            r#"<text x="{}" y="{}" text-anchor="start" font-size="12" font-weight="bold" fill="black">{} {:.2}% (60d {})</text>"#,
            x + 5 + col * (width / 2),
            footer_y,
            name,
            last.value,
            bp(change)
        ));
    }

    svg
}

/// The calendar window every panel shares as its x axis, so the same date
/// sits at the same horizontal position in all four charts.
#[derive(Debug, Clone, Copy)]
struct TimeSpan {
    start: NaiveDate,
    end: NaiveDate,
}

/// The inner plotting area of a chart panel, together with the value range
/// mapped onto it.
///
/// Every element of a chart — the curve, threshold lines, gradient stops and
/// axis labels — must be positioned through one shared frame. Previously the
/// callers padded the range so their thresholds stayed on screen while the
/// plotting helper re-derived a tighter range from the data alone, so the
/// dashed threshold lines were drawn at a different scale than the curve they
/// were meant to annotate.
struct ChartFrame {
    span: TimeSpan,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    min: f64,
    max: f64,
}

impl ChartFrame {
    /// `panel_*` is the outer bordered box; the plot area is inset to leave
    /// room for the title row and the y-axis labels.
    fn new(
        span: TimeSpan,
        panel_x: i32,
        panel_y: i32,
        panel_w: i32,
        panel_h: i32,
        min: f64,
        max: f64,
    ) -> Self {
        Self {
            span,
            x: panel_x + 40,
            y: panel_y + 35,
            w: panel_w - 50,
            h: panel_h - 55,
            min,
            max: if max > min { max } else { min + 1.0 },
        }
    }

    fn range(&self) -> f64 {
        self.max - self.min
    }

    fn bottom(&self) -> i32 {
        self.y + self.h
    }

    /// Horizontal position of a `YYYY-MM-DD` date within the shared span.
    /// Dates outside it are clamped to the edges.
    fn px(&self, date: &str) -> i32 {
        let total = (self.span.end - self.span.start).num_days().max(1) as f64;
        let frac = NaiveDate::parse_from_str(date, "%Y-%m-%d")
            .map(|d| (d - self.span.start).num_days() as f64 / total)
            .unwrap_or(0.0)
            .clamp(0.0, 1.0);
        self.x + (frac * self.w as f64).round() as i32
    }

    /// Vertical position of `value` (higher values sit nearer the top).
    fn py(&self, value: f64) -> i32 {
        self.bottom() - ((value - self.min) / self.range() * self.h as f64) as i32
    }

    /// Height of `value` as a percentage measured from the bottom of the
    /// frame — the coordinate space SVG gradient stops use.
    fn pct(&self, value: f64) -> f64 {
        ((value - self.min) / self.range() * 100.0).clamp(0.0, 100.0)
    }

    fn polyline(&self, points: &[DataPoint]) -> String {
        let mut path = String::new();
        for (i, point) in points.iter().enumerate() {
            let cmd = if i == 0 { "M" } else { " L" };
            path.push_str(&format!(
                "{} {} {}",
                cmd,
                self.px(&point.date),
                self.py(point.value)
            ));
        }
        path
    }

    fn axis_labels(&self, offset: i32, format: impl Fn(f64) -> String) -> String {
        svg_common::axis_minmax_labels(
            (self.x - offset) as f64,
            (self.y + 5) as f64,
            self.bottom() as f64,
            &format(self.max),
            &format(self.min),
        )
    }

    fn threshold_line(&self, value: f64, color: &str) -> String {
        format!(
            r#"<line x1="{}" y1="{}" x2="{}" y2="{}" stroke="{}" stroke-width="2" stroke-dasharray="8,4"/>"#,
            self.x,
            self.py(value),
            self.x + self.w,
            self.py(value),
            color
        )
    }
}

/// Min and max value of a series. Callers early-return on empty input, so the
/// fallbacks are unreachable in practice.
fn data_bounds(points: &[DataPoint]) -> (f64, f64) {
    let min = points
        .iter()
        .map(|p| p.value)
        .min_by(f64::total_cmp)
        .unwrap_or(0.0);
    let max = points
        .iter()
        .map(|p| p.value)
        .max_by(f64::total_cmp)
        .unwrap_or(1.0);
    (min, max)
}

/// A vertical gradient (0% = bottom of the frame, 100% = top) wrapped in its
/// own `<defs>` block. Stop offsets come from `ChartFrame::pct` so the colour
/// bands line up with the values they represent.
fn gradient_def(id: &str, stops: &[(f64, &str)]) -> String {
    let mut out = format!(
        r#"<defs><linearGradient id="{}" x1="0%" y1="100%" x2="0%" y2="0%">"#,
        id
    );
    for (offset, color) in stops {
        out.push_str(&format!(
            r#"<stop offset="{}%" style="stop-color:{};stop-opacity:1" />"#,
            offset, color
        ));
    }
    out.push_str(r#"</linearGradient></defs>"#);
    out
}

/// Filled area under the series, plus min/max axis labels.
fn draw_area_series(svg: &mut String, points: &[DataPoint], frame: &ChartFrame, fill: &str) {
    if points.is_empty() {
        return;
    }

    let first_x = frame.px(&points[0].date);
    let last_x = frame.px(&points[points.len() - 1].date);
    let mut path = format!("M {} {}", first_x, frame.bottom());
    for point in points {
        path.push_str(&format!(
            " L {} {}",
            frame.px(&point.date),
            frame.py(point.value)
        ));
    }
    path.push_str(&format!(" L {} {} Z", last_x, frame.bottom()));

    svg.push_str(&format!(
        r#"<path d="{}" fill="{}" fill-opacity="0.3" stroke="black" stroke-width="1"/>"#,
        path, fill
    ));
    svg.push_str(&frame.axis_labels(5, |v| format!("{:.1}", v)));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn series(start: &str, values: &[f64]) -> Vec<DataPoint> {
        let start = NaiveDate::parse_from_str(start, "%Y-%m-%d").unwrap();
        values
            .iter()
            .enumerate()
            .map(|(i, &value)| DataPoint {
                date: (start + chrono::Duration::days(i as i64))
                    .format("%Y-%m-%d")
                    .to_string(),
                value,
            })
            .collect()
    }

    #[test]
    fn leg_change_thresholds() {
        assert_eq!(classify_leg_change(None), LegTrend::Steady);
        assert_eq!(classify_leg_change(Some(-0.3)), LegTrend::Steady);
        assert_eq!(classify_leg_change(Some(0.099)), LegTrend::Steady);
        assert_eq!(classify_leg_change(Some(0.10)), LegTrend::Widening);
        assert_eq!(classify_leg_change(Some(0.20)), LegTrend::WideningFast);
    }

    #[test]
    fn credit_quality_classifies_each_leg_separately() {
        // CCC jumps 25% after the lookback; BB stays flat.
        let n = LEG_LOOKBACK_OBS + 5;
        let ccc: Vec<f64> = (0..n)
            .map(|i| if i < LEG_LOOKBACK_OBS { 8.0 } else { 10.0 })
            .collect();
        let ccc = series("2026-01-01", &ccc);
        let bb = series("2026-01-01", &vec![2.0; n]);
        let start = NaiveDate::parse_from_str("2026-01-01", "%Y-%m-%d").unwrap();

        let data = build_credit_quality(&ccc, &bb, start);
        assert_eq!(data.ccc.len(), n);
        assert_eq!(data.ccc_trends.len(), n);
        assert_eq!(data.bb_trends.len(), n);
        // No full lookback yet: steady.
        assert_eq!(data.ccc_trends[0], LegTrend::Steady);
        assert_eq!(data.ccc_trends[n - 1], LegTrend::WideningFast);
        assert_eq!(data.bb_trends[n - 1], LegTrend::Steady);
        assert!((data.ccc_change.unwrap() - 0.25).abs() < 1e-9);
        assert_eq!(data.bb_change, Some(0.0));
    }

    #[test]
    fn credit_quality_windows_after_computing_change() {
        let n = LEG_LOOKBACK_OBS + 10;
        let ccc = series("2026-01-01", &vec![8.0; n]);
        let bb = series("2026-01-01", &vec![2.0; n]);
        // Window starts after the warm-up, but changes are still available.
        let start = NaiveDate::parse_from_str(&ccc[LEG_LOOKBACK_OBS].date, "%Y-%m-%d").unwrap();
        let data = build_credit_quality(&ccc, &bb, start);
        assert_eq!(data.ccc.len(), 10);
        assert_eq!(data.ccc_change, Some(0.0));
    }

    #[test]
    fn cut_thresholds_are_in_basis_points() {
        assert_eq!(classify_cut_change(None), CutTrend::Steady);
        assert_eq!(classify_cut_change(Some(40.0)), CutTrend::Steady);
        assert_eq!(classify_cut_change(Some(-49.0)), CutTrend::Steady);
        assert_eq!(classify_cut_change(Some(-50.0)), CutTrend::Cuts);
        assert_eq!(classify_cut_change(Some(-100.0)), CutTrend::CutsFast);
    }

    #[test]
    fn rates_measure_three_month_fall_in_bp() {
        // 3M drops from 5.0% to 3.8% after the lookback (-120bp); 10Y flat.
        let n = LEG_LOOKBACK_OBS + 5;
        let three: Vec<f64> = (0..n)
            .map(|i| if i < LEG_LOOKBACK_OBS { 5.0 } else { 3.8 })
            .collect();
        let start = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        let data = build_rates(
            &series("2026-01-01", &vec![4.0; n]),
            &series("2026-01-01", &three),
            start,
        );
        assert_eq!(data.cut_trends.len(), n);
        assert_eq!(data.cut_trends[0], CutTrend::Steady);
        assert_eq!(data.cut_trends[n - 1], CutTrend::CutsFast);
        assert!((data.three_month_change_bp.unwrap() + 120.0).abs() < 1e-6);
        assert_eq!(data.ten_year_change_bp, Some(0.0));
    }

    fn rates_svg(ten: f64, three: f64) -> String {
        let n = LEG_LOOKBACK_OBS + 5;
        let start = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        let rates = build_rates(
            &series("2026-01-01", &vec![ten; n]),
            &series("2026-01-01", &vec![three; n]),
            start,
        );
        let fred = FredData {
            vix: SeriesData {
                name: String::new(),
                points: Vec::new(),
            },
            vix_term_ratio: None,
            sp500_drawdown: None,
            credit_quality: CreditQualityData::default(),
            credit_spread: SeriesData {
                name: String::new(),
                points: Vec::new(),
            },
            rates,
            end_date: "20260306".into(),
            duration: 64,
        };
        let span = TimeSpan {
            start,
            end: NaiveDate::from_ymd_opt(2026, 3, 6).unwrap(),
        };
        generate_yield_curve_chart(&fred, 410, 245, 380, 200, span)
    }

    #[test]
    fn yield_chart_names_inversion() {
        let svg = rates_svg(4.0, 4.5);
        assert!(svg.contains("Inverted"));
        assert!(svg.contains("ycInv_410_245"));
        assert!(rates_svg(4.5, 4.0).contains("Normal"));
    }

    #[test]
    fn join_drops_dates_missing_from_either_series() {
        let a = series("2026-01-01", &[1.0, 2.0, 3.0]);
        let mut b = series("2026-01-01", &[10.0, 20.0, 30.0]);
        b.remove(1);
        let joined = join_on_date(&a, &b);
        assert_eq!(joined.len(), 2);
        assert_eq!(joined[1].0.value, 3.0);
        assert_eq!(joined[1].1.value, 30.0);
        assert_eq!(latest_ratio(&a, &b), Some(0.1));
    }

    #[test]
    fn drawdown_is_relative_to_window_high() {
        let pts = series("2026-01-01", &[100.0, 120.0, 90.0]);
        assert!((drawdown_from_high(&pts).unwrap() + 0.25).abs() < 1e-9);
        assert_eq!(drawdown_from_high(&[]), None);
    }

    #[test]
    fn credit_quality_chart_names_regime_from_both_legs() {
        let n = LEG_LOOKBACK_OBS + 5;
        let rising: Vec<f64> = (0..n).map(|i| 2.0 + i as f64 * 0.05).collect();
        let data = build_credit_quality(
            &series("2026-01-01", &rising),
            &series("2026-01-01", &rising),
            NaiveDate::parse_from_str("2026-01-01", "%Y-%m-%d").unwrap(),
        );
        let span = TimeSpan {
            start: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            end: NaiveDate::from_ymd_opt(2026, 3, 6).unwrap(),
        };
        let svg = generate_credit_quality_chart(&data, 10, 35, 380, 200, span);
        assert!(svg.contains("Both Widening"));
        // One clip path per strip, with distinct ids.
        assert!(svg.contains("cqClip_10_35_0") && svg.contains("cqClip_10_35_1"));
    }
}

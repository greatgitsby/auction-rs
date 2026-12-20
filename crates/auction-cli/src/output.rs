use crate::cli::OutputFormat;
use anyhow::Result;
use auction_core::{Auction, CacheStats, Category, Condition, Listing, ListingDetail, Site};
use comfy_table::{
    Cell, CellAlignment, Color, ContentArrangement, Table, modifiers::UTF8_ROUND_CORNERS,
    presets::UTF8_FULL,
};
use serde::Serialize;
use std::io::{self, BufWriter, Write};

pub fn write_auctions(auctions: &[Auction], format: OutputFormat, now_ts: i64) -> Result<()> {
    let stdout = io::stdout();
    let mut out = BufWriter::with_capacity(64 * 1024, stdout.lock());

    match format {
        OutputFormat::Json => {
            serde_json::to_writer_pretty(&mut out, auctions)?;
            writeln!(out)?;
        }
        OutputFormat::Jsonl => {
            for a in auctions {
                serde_json::to_writer(&mut out, a)?;
                writeln!(out)?;
            }
        }
        OutputFormat::Csv => {
            let mut wtr = csv::Writer::from_writer(&mut out);
            wtr.write_record([
                "id",
                "status",
                "item_count",
                "affiliate",
                "city",
                "state",
                "zip",
                "ends_in",
                "ends_unix",
                "title",
                "url",
            ])?;
            for a in auctions {
                wtr.write_record([
                    a.id.to_string(),
                    a.status.as_str().to_string(),
                    a.item_count.to_string(),
                    a.affiliate_name.clone(),
                    a.city.clone(),
                    a.state.clone(),
                    a.zip.clone(),
                    format_remaining(a.seconds_remaining(now_ts)),
                    a.effective_end_ts()
                        .map(|t| t.to_string())
                        .unwrap_or_default(),
                    a.title.clone(),
                    a.url.clone(),
                ])?;
            }
            wtr.flush()?;
        }
        OutputFormat::Table => {
            let mut table = new_table();
            table.set_header(vec![
                "ID", "Status", "Items", "Location", "Ends In", "Title",
            ]);

            for a in auctions {
                let rem = a.seconds_remaining(now_ts);
                let status_color = match a.status {
                    auction_core::AuctionStatus::Open => Color::Green,
                    auction_core::AuctionStatus::Upcoming => Color::Yellow,
                    _ => Color::DarkGrey,
                };
                table.add_row(vec![
                    Cell::new(a.id).set_alignment(CellAlignment::Right),
                    Cell::new(a.status.as_str()).fg(status_color),
                    Cell::new(a.item_count).set_alignment(CellAlignment::Right),
                    Cell::new(truncate(&a.location_label(), 22)),
                    Cell::new(format_remaining(rem)).fg(time_color(rem)),
                    Cell::new(truncate(&a.title, 64)),
                ]);
            }

            writeln!(out, "{table}")?;
        }
    }

    out.flush()?;
    Ok(())
}

pub fn write_listings(
    listings: &[Listing],
    format: OutputFormat,
    now_ts: i64,
    show_urls: bool,
) -> Result<()> {
    let stdout = io::stdout();
    let mut out = BufWriter::with_capacity(128 * 1024, stdout.lock());

    match format {
        OutputFormat::Json => {
            serde_json::to_writer_pretty(&mut out, listings)?;
            writeln!(out)?;
        }
        OutputFormat::Jsonl => {
            for item in listings {
                serde_json::to_writer(&mut out, item)?;
                writeln!(out)?;
            }
        }
        OutputFormat::Csv => {
            let mut wtr = csv::Writer::from_writer(&mut out);
            wtr.write_record([
                "id",
                "auction_id",
                "lot_number",
                "title",
                "condition",
                "current_bid",
                "minimum_bid",
                "all_in_cost",
                "next_bid_all_in",
                "retail_price",
                "retail_discount_pct",
                "est_gross_spread",
                "bid_count",
                "buyer_premium_pct",
                "tax_rate_pct",
                "lot_fee",
                "quantity",
                "category",
                "affiliate",
                "city",
                "state",
                "ends_in",
                "display_end_time",
                "url",
            ])?;
            for it in listings {
                wtr.write_record([
                    it.id.to_string(),
                    it.auction_id.to_string(),
                    it.lot_number.clone(),
                    it.title.clone(),
                    it.condition.as_str().to_string(),
                    format!("{:.2}", it.current_bid),
                    format!("{:.2}", it.minimum_bid),
                    format!("{:.2}", it.all_in_cost),
                    format!("{:.2}", it.next_bid_all_in),
                    it.retail_price
                        .map(|v| format!("{v:.2}"))
                        .unwrap_or_default(),
                    it.retail_discount_pct
                        .map(|v| format!("{v:.1}"))
                        .unwrap_or_default(),
                    it.est_gross_spread
                        .map(|v| format!("{v:.2}"))
                        .unwrap_or_default(),
                    it.bid_count.to_string(),
                    format!("{:.2}", it.buyer_premium_pct),
                    format!("{:.3}", it.tax_rate_pct),
                    format!("{:.2}", it.convenience_fee),
                    it.quantity.to_string(),
                    it.category_name.clone(),
                    it.affiliate_name.clone(),
                    it.city.clone(),
                    it.state.clone(),
                    format_remaining(it.seconds_remaining(now_ts)),
                    it.display_end_time.clone(),
                    it.url.clone(),
                ])?;
            }
            wtr.flush()?;
        }
        OutputFormat::Table => {
            let mut table = new_table();
            let mut headers = vec![
                "Auction", "Lot", "Bid", "All-In", "Retail", "Disc%", "Spread", "Bids", "Cond",
                "Ends", "Loc", "Title",
            ];
            if show_urls {
                headers.push("URL");
            }
            table.set_header(headers);

            for it in listings {
                let rem = it.seconds_remaining(now_ts);
                let disc_cell = match it.retail_discount_pct {
                    Some(d) => {
                        let c = if d >= 75.0 {
                            Color::Green
                        } else if d >= 50.0 {
                            Color::Cyan
                        } else if d < 0.0 {
                            Color::Red
                        } else {
                            Color::Reset
                        };
                        Cell::new(format!("{d:.0}%"))
                            .set_alignment(CellAlignment::Right)
                            .fg(c)
                    }
                    None => Cell::new("-").set_alignment(CellAlignment::Right),
                };

                let spread_cell = match it.est_gross_spread {
                    Some(s) => {
                        let c = if s >= 75.0 {
                            Color::Green
                        } else if s >= 25.0 {
                            Color::Cyan
                        } else if s < 0.0 {
                            Color::Red
                        } else {
                            Color::Reset
                        };
                        Cell::new(format!("${s:.0}"))
                            .set_alignment(CellAlignment::Right)
                            .fg(c)
                    }
                    None => Cell::new("-").set_alignment(CellAlignment::Right),
                };

                let retail_cell = match it.retail_price {
                    Some(r) => Cell::new(format!("${r:.0}")).set_alignment(CellAlignment::Right),
                    None => Cell::new("-").set_alignment(CellAlignment::Right),
                };

                let cond_cell =
                    Cell::new(short_condition(it.condition)).fg(condition_color(it.condition));

                let mut row = vec![
                    Cell::new(it.auction_id).set_alignment(CellAlignment::Right),
                    Cell::new(truncate(&it.lot_number, 10)),
                    Cell::new(format!("${:.2}", it.effective_bid()))
                        .set_alignment(CellAlignment::Right),
                    Cell::new(format!("${:.2}", it.all_in_cost))
                        .set_alignment(CellAlignment::Right),
                    retail_cell,
                    disc_cell,
                    spread_cell,
                    Cell::new(it.bid_count).set_alignment(CellAlignment::Right),
                    cond_cell,
                    Cell::new(format_remaining(rem)).fg(time_color(rem)),
                    Cell::new(truncate(&it.location_label(), 14)),
                    Cell::new(truncate(&it.title, if show_urls { 38 } else { 52 })),
                ];
                if show_urls {
                    row.push(Cell::new(&it.url));
                }
                table.add_row(row);
            }

            writeln!(out, "{table}")?;
        }
    }

    out.flush()?;
    Ok(())
}

pub fn write_item_detail(
    detail: &ListingDetail,
    format: OutputFormat,
    history_limit: usize,
) -> Result<()> {
    let stdout = io::stdout();
    let mut out = BufWriter::new(stdout.lock());

    match format {
        OutputFormat::Json => {
            serde_json::to_writer_pretty(&mut out, detail)?;
            writeln!(out)?;
        }
        OutputFormat::Jsonl => {
            serde_json::to_writer(&mut out, detail)?;
            writeln!(out)?;
        }
        OutputFormat::Csv => {
            let mut wtr = csv::Writer::from_writer(&mut out);
            wtr.write_record([
                "id",
                "auction_id",
                "lot_number",
                "title",
                "current_bid",
                "minimum_bid",
                "buyer_premium_pct",
                "tax_rate_pct",
                "all_in_cost",
                "next_bid_all_in",
                "retail_price",
                "retail_discount_pct",
                "est_gross_spread",
                "bid_count",
                "condition",
                "end_time_display",
                "url",
            ])?;
            wtr.write_record([
                detail.id.to_string(),
                detail.auction_id.to_string(),
                detail.lot_number.clone(),
                detail.title.clone(),
                format!("{:.2}", detail.current_bid),
                format!("{:.2}", detail.minimum_bid),
                format!("{:.2}", detail.buyer_premium_pct),
                format!("{:.3}", detail.tax_rate_pct),
                format!("{:.2}", detail.all_in_cost),
                format!("{:.2}", detail.next_bid_all_in),
                detail
                    .retail_price
                    .map(|v| format!("{v:.2}"))
                    .unwrap_or_default(),
                detail
                    .retail_discount_pct
                    .map(|v| format!("{v:.1}"))
                    .unwrap_or_default(),
                detail
                    .est_gross_spread
                    .map(|v| format!("{v:.2}"))
                    .unwrap_or_default(),
                detail.bid_count.to_string(),
                detail.condition.as_str().to_string(),
                detail.end_time_display.clone(),
                detail.url.clone(),
            ])?;
            wtr.flush()?;
        }
        OutputFormat::Table => {
            let mut table = new_table();
            table.set_header(vec!["Field", "Value"]);
            table.add_row(vec!["Item ID", &detail.id.to_string()]);
            table.add_row(vec!["Auction ID", &detail.auction_id.to_string()]);
            table.add_row(vec!["Lot", &detail.lot_number]);
            table.add_row(vec!["Title", &detail.title]);
            if !detail.description.is_empty() {
                table.add_row(vec!["Description", &detail.description]);
            }
            table.add_row(vec!["Auction", &detail.auction_title]);
            table.add_row(vec!["Category", &detail.category_name]);
            table.add_row(vec!["Condition", detail.condition.as_str()]);
            if detail.quantity > 1 {
                table.add_row(vec!["Quantity", &detail.quantity.to_string()]);
            }
            if let Some(buy_now) = detail.buy_now {
                table.add_row(vec!["Buy Now", &format!("${buy_now:.2}")]);
            }
            if detail.has_reserve {
                table.add_row(vec![
                    "Reserve",
                    if detail.reserve_met { "Met" } else { "Not Met" },
                ]);
            }
            if !detail.bidding_status.is_empty() {
                table.add_row(vec!["Status", &detail.bidding_status]);
            }
            if !detail.shipping_from_zip.is_empty() {
                table.add_row(vec!["Ships From", &detail.shipping_from_zip]);
            }
            if !detail.disclaimers.is_empty() {
                table.add_row(vec!["Disclaimers", &truncate(&detail.disclaimers, 140)]);
            }
            table.add_row(vec![
                "Pricing",
                &format!(
                    "Current: ${:.2} | Min Next: ${:.2} | Bids: {} (Leader: {})",
                    detail.current_bid,
                    detail.minimum_bid,
                    detail.bid_count,
                    if detail.high_bidder.is_empty() {
                        "-"
                    } else {
                        &detail.high_bidder
                    }
                ),
            ]);
            table.add_row(vec![
                "Fees & Landed",
                &format!(
                    "BP: {:.1}% | Tax: {:.3}% | Fee: ${:.2} | All-In Now: ${:.2} | Next Bid All-In: ${:.2}",
                    detail.buyer_premium_pct,
                    detail.tax_rate_pct,
                    detail.convenience_fee,
                    detail.all_in_cost,
                    detail.next_bid_all_in
                ),
            ]);
            if let Some(retail) = detail.retail_price {
                table.add_row(vec![
                    "Retail Analysis",
                    &format!(
                        "Retail: ${:.2} | Est Spread: ${:.2} | Discount: {:.1}%",
                        retail,
                        detail.est_gross_spread.unwrap_or(0.0),
                        detail.retail_discount_pct.unwrap_or(0.0)
                    ),
                ]);
            }
            table.add_row(vec!["Closes", &detail.end_time_display]);
            table.add_row(vec![
                "Location",
                &format!(
                    "{}, {}, {} {}",
                    detail.address, detail.city, detail.state, detail.zip
                ),
            ]);
            if !detail.removal_info.is_empty() {
                table.add_row(vec!["Removal", &truncate(&detail.removal_info, 140)]);
            }
            if !detail.payment_info.is_empty() {
                table.add_row(vec!["Payment", &truncate(&detail.payment_info, 140)]);
            }
            table.add_row(vec!["URL", &detail.url]);
            table.add_row(vec!["Images", &format!("{} photo(s)", detail.images.len())]);
            writeln!(out, "{table}")?;

            if !detail.bid_history.is_empty() && history_limit > 0 {
                writeln!(
                    out,
                    "\nRecent Bid History (latest {}):",
                    history_limit.min(detail.bid_history.len())
                )?;
                let mut htable = new_table();
                htable.set_header(vec!["Bid", "Bidder", "Time"]);
                for b in detail.bid_history.iter().take(history_limit) {
                    htable.add_row(vec![
                        Cell::new(format!("${:.2}", b.amount)).set_alignment(CellAlignment::Right),
                        Cell::new(&b.bidder),
                        Cell::new(&b.time),
                    ]);
                }
                writeln!(out, "{htable}")?;
            }
        }
    }

    out.flush()?;
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct LocationSummary {
    pub name: String,
    pub state: String,
    pub city: String,
    pub open_auctions: usize,
    pub open_items: u32,
}

pub fn write_locations(locations: &[LocationSummary], format: OutputFormat) -> Result<()> {
    let stdout = io::stdout();
    let mut out = BufWriter::new(stdout.lock());

    match format {
        OutputFormat::Json => {
            serde_json::to_writer_pretty(&mut out, locations)?;
            writeln!(out)?;
        }
        OutputFormat::Jsonl => {
            for l in locations {
                serde_json::to_writer(&mut out, l)?;
                writeln!(out)?;
            }
        }
        OutputFormat::Csv => {
            let mut wtr = csv::Writer::from_writer(&mut out);
            wtr.write_record(["name", "city", "state", "open_auctions", "open_items"])?;
            for l in locations {
                wtr.write_record([
                    l.name.clone(),
                    l.city.clone(),
                    l.state.clone(),
                    l.open_auctions.to_string(),
                    l.open_items.to_string(),
                ])?;
            }
            wtr.flush()?;
        }
        OutputFormat::Table => {
            let mut table = new_table();
            table.set_header(vec![
                "Affiliate / Warehouse",
                "City",
                "State",
                "Open Auctions",
                "Open Items",
            ]);
            for l in locations {
                table.add_row(vec![
                    Cell::new(&l.name),
                    Cell::new(&l.city),
                    Cell::new(&l.state),
                    Cell::new(l.open_auctions).set_alignment(CellAlignment::Right),
                    Cell::new(l.open_items).set_alignment(CellAlignment::Right),
                ]);
            }
            writeln!(out, "{table}")?;
        }
    }

    out.flush()?;
    Ok(())
}

#[derive(Debug, Serialize)]
struct SiteSummary {
    id: &'static str,
    name: &'static str,
    url: &'static str,
    notes: &'static str,
}

pub fn write_sites(format: OutputFormat) -> Result<()> {
    let sites = Site::ALL.map(|site| SiteSummary {
        id: site.id(),
        name: site.name(),
        url: site.home_url(),
        notes: site.notes(),
    });
    let stdout = io::stdout();
    let mut out = BufWriter::new(stdout.lock());

    match format {
        OutputFormat::Json => {
            serde_json::to_writer_pretty(&mut out, &sites)?;
            writeln!(out)?;
        }
        OutputFormat::Jsonl => {
            for site in &sites {
                serde_json::to_writer(&mut out, site)?;
                writeln!(out)?;
            }
        }
        OutputFormat::Csv => {
            let mut wtr = csv::Writer::from_writer(&mut out);
            for site in &sites {
                wtr.serialize(site)?;
            }
            wtr.flush()?;
        }
        OutputFormat::Table => {
            let mut table = new_table();
            table.set_header(vec!["--site", "Name", "URL", "Notes"]);
            for site in &sites {
                table.add_row(vec![site.id, site.name, site.url, site.notes]);
            }
            writeln!(out, "{table}")?;
        }
    }

    out.flush()?;
    Ok(())
}

pub fn write_categories(categories: &[Category], format: OutputFormat) -> Result<()> {
    let stdout = io::stdout();
    let mut out = BufWriter::new(stdout.lock());

    match format {
        OutputFormat::Json => {
            serde_json::to_writer_pretty(&mut out, categories)?;
            writeln!(out)?;
        }
        OutputFormat::Jsonl => {
            for c in categories {
                serde_json::to_writer(&mut out, c)?;
                writeln!(out)?;
            }
        }
        OutputFormat::Csv => {
            let mut wtr = csv::Writer::from_writer(&mut out);
            wtr.write_record(["id", "name"])?;
            for c in categories {
                wtr.write_record([c.id.to_string(), c.name.clone()])?;
            }
            wtr.flush()?;
        }
        OutputFormat::Table => {
            let mut table = new_table();
            table.set_header(vec!["ID", "Category"]);
            for c in categories {
                table.add_row(vec![
                    Cell::new(c.id).set_alignment(CellAlignment::Right),
                    Cell::new(&c.name),
                ]);
            }
            writeln!(out, "{table}")?;
        }
    }

    out.flush()?;
    Ok(())
}

pub fn write_cache_stats(stats: &CacheStats, format: OutputFormat) -> Result<()> {
    let stdout = io::stdout();
    let mut out = BufWriter::new(stdout.lock());

    match format {
        OutputFormat::Json => {
            serde_json::to_writer_pretty(&mut out, stats)?;
            writeln!(out)?;
        }
        OutputFormat::Jsonl => {
            serde_json::to_writer(&mut out, stats)?;
            writeln!(out)?;
        }
        OutputFormat::Csv => {
            let mut wtr = csv::Writer::from_writer(&mut out);
            wtr.write_record([
                "directory",
                "file_count",
                "total_bytes",
                "newest_age_secs",
                "oldest_age_secs",
            ])?;
            wtr.write_record([
                stats.directory.display().to_string(),
                stats.file_count.to_string(),
                stats.total_bytes.to_string(),
                stats
                    .newest_age_secs
                    .map(|v| v.to_string())
                    .unwrap_or_default(),
                stats
                    .oldest_age_secs
                    .map(|v| v.to_string())
                    .unwrap_or_default(),
            ])?;
            wtr.flush()?;
        }
        OutputFormat::Table => {
            let mut table = new_table();
            table.set_header(vec!["Metric", "Value"]);
            table.add_row(vec!["Directory", &stats.directory.display().to_string()]);
            table.add_row(vec!["Cached Snapshots", &stats.file_count.to_string()]);
            table.add_row(vec!["Disk Size", &format_bytes(stats.total_bytes)]);
            table.add_row(vec![
                "Newest Entry Age",
                &stats
                    .newest_age_secs
                    .map(|s| format!("{s}s"))
                    .unwrap_or_else(|| "-".into()),
            ]);
            table.add_row(vec![
                "Oldest Entry Age",
                &stats
                    .oldest_age_secs
                    .map(|s| format!("{s}s"))
                    .unwrap_or_else(|| "-".into()),
            ]);
            writeln!(out, "{table}")?;
        }
    }

    out.flush()?;
    Ok(())
}

fn new_table() -> Table {
    let mut table = Table::new();
    table
        .load_preset(UTF8_FULL)
        .apply_modifier(UTF8_ROUND_CORNERS)
        .set_content_arrangement(ContentArrangement::Dynamic);
    table
}

pub fn format_remaining(rem: Option<i64>) -> String {
    let Some(secs) = rem else {
        return "-".into();
    };
    if secs < 0 {
        return "ended".into();
    }
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    let s = secs % 60;

    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else if mins > 0 {
        format!("{mins}m {s}s")
    } else {
        format!("{s}s")
    }
}

fn time_color(rem: Option<i64>) -> Color {
    match rem {
        Some(s) if s < 0 => Color::DarkGrey,
        Some(s) if s <= 1_800 => Color::Red,
        Some(s) if s <= 7_200 => Color::Yellow,
        _ => Color::Reset,
    }
}

fn short_condition(c: Condition) -> &'static str {
    match c {
        Condition::Sealed => "sealed",
        Condition::New => "new",
        Condition::LikeNew => "like-new",
        Condition::OpenBox => "open",
        Condition::PowersOn => "pwr-on",
        Condition::Used => "used",
        Condition::Damaged => "dmg",
        Condition::PartsOrMissing => "parts",
        Condition::Unknown => "-",
    }
}

fn condition_color(c: Condition) -> Color {
    match c {
        Condition::Sealed | Condition::New => Color::Green,
        Condition::LikeNew | Condition::OpenBox | Condition::PowersOn => Color::Cyan,
        Condition::Used => Color::Yellow,
        Condition::Damaged | Condition::PartsOrMissing => Color::Red,
        Condition::Unknown => Color::DarkGrey,
    }
}

pub fn truncate(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    if max_chars <= 1 {
        return "…".into();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

mod cli;
mod output;

use anyhow::Result;
use auction_core::{
    Auction, AuctionFetchError, AuctionFilter, AuctionSort, AuctionSource, AuctionStatus,
    AuctionTarget, CachePolicy, ClientConfig, DiskCache, EnrichmentPipeline, FetchEngine,
    FetchOptions, FetchReport, FetchStats, Listing, ListingSort, ShowClosed, Site, SiteAdapter,
};
use chrono::Utc;
use clap::Parser;
use cli::{
    AuctionsArgs, CacheAction, Cli, Command, DealsArgs, ItemArgs, ListingsArgs, LocationsArgs,
    OutputFormat, SearchArgs, WatchArgs, status_arg_to_filter,
};
use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle};
use output::{
    LocationSummary, format_remaining, truncate, write_auctions, write_cache_stats,
    write_categories, write_item_detail, write_listings, write_locations, write_sites,
};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, IsTerminal, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    let default_level = if cli.verbose { "debug" } else { "warn" };
    let env_filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_level));
    tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_writer(std::io::stderr)
        .init();

    if let Command::Cache(ref args) = cli.command {
        let disk_cache = match cli.cache_dir.clone() {
            Some(dir) => DiskCache::open(dir)?,
            None => DiskCache::open_default()?,
        };
        return run_cache(&disk_cache, &args.action, cli.output);
    }

    if matches!(cli.command, Command::Sites) {
        return write_sites(cli.output);
    }

    let Some(site) = cli.site.map(Site::from) else {
        anyhow::bail!(
            "choose an auction site with --site or AUCTION_SITE: {}",
            Site::ALL.map(Site::id).join(", ")
        );
    };
    let concurrency = cli
        .concurrency
        .unwrap_or_else(|| site.default_concurrency());

    let cache = if cli.no_cache {
        None
    } else {
        let disk_cache = match cli.cache_dir.clone() {
            Some(dir) => DiskCache::open(dir)?,
            None => DiskCache::open_default()?,
        };
        Some(Arc::new(disk_cache.for_site(site)))
    };

    let cache_policy = if cli.no_cache {
        CachePolicy::Disabled
    } else if cli.refresh || cli.cache_ttl.is_zero() {
        CachePolicy::Refresh
    } else {
        CachePolicy::Ttl(cli.cache_ttl)
    };

    let mut client_cfg = ClientConfig {
        timeout: cli.timeout,
        pool_max_idle_per_host: concurrency.max(16) * 2,
        ..ClientConfig::for_site(site)
    };
    if let Some(base_url) = cli.base_url.clone() {
        client_cfg.base_url = base_url;
    }
    let client = Arc::new(SiteAdapter::new(site, client_cfg));
    let pipeline = Arc::new(EnrichmentPipeline::with_reseller_defaults(cli.tax_rate));
    let engine = FetchEngine::new(Arc::clone(&client), cache, Arc::clone(&pipeline));

    match cli.command {
        Command::Auctions(args) => {
            run_auctions(&engine, &args, cache_policy, cli.output, cli.quiet).await
        }
        Command::Listings(args) => {
            run_listings(
                &engine,
                site,
                &args,
                cache_policy,
                concurrency,
                cli.output,
                cli.quiet,
            )
            .await
        }
        Command::Search(args) => {
            run_search(
                &engine,
                site,
                &pipeline,
                &args,
                cache_policy,
                concurrency,
                cli.output,
                cli.quiet,
            )
            .await
        }
        Command::Deals(args) => {
            run_deals(
                &engine,
                site,
                &args,
                cache_policy,
                concurrency,
                cli.output,
                cli.quiet,
            )
            .await
        }
        Command::Item(args) => run_item(&engine, site, &args, cli.tax_rate, cli.output).await,
        Command::Watch(args) => {
            run_watch(&engine, site, &args, concurrency, cli.output, cli.quiet).await
        }
        Command::Locations(args) => {
            run_locations(&engine, &args, cache_policy, cli.output, cli.quiet).await
        }
        Command::Categories => run_categories(&engine, cache_policy, cli.output).await,
        Command::Cache(_) | Command::Sites => unreachable!(),
    }
}

fn run_cache(cache: &DiskCache, action: &CacheAction, format: OutputFormat) -> Result<()> {
    match action {
        CacheAction::Status => {
            let stats = cache.stats()?;
            write_cache_stats(&stats, format)?;
        }
        CacheAction::Clear => {
            let removed = cache.clear()?;
            eprintln!(
                "Cleared {removed} cached file(s) from {}",
                cache.dir().display()
            );
        }
    }
    Ok(())
}

async fn run_auctions<S: AuctionSource>(
    engine: &FetchEngine<S>,
    args: &AuctionsArgs,
    policy: CachePolicy,
    format: OutputFormat,
    quiet: bool,
) -> Result<()> {
    let start = Instant::now();
    let (auctions, from_cache) = engine.fetch_auctions(args.past, policy).await?;
    let total_fetched = auctions.len();
    let now_ts = Utc::now().timestamp();

    let filter = AuctionFilter {
        status: status_arg_to_filter(args.status, args.past),
        affiliate: args.affiliate.clone(),
        state: args.state.clone(),
        city: args.city.clone(),
        keyword: args.keyword.clone(),
        min_items: args.min_items,
        ending_within: args.ending_within,
        lots_may_end_within: None,
        include_empty: args.include_empty,
    };

    let mut matched = filter.apply(auctions, now_ts, args.sort.into());
    let total_matched = matched.len();
    let total_items: u64 = matched.iter().map(|a| u64::from(a.item_count)).sum();
    if let Some(n) = args.limit {
        matched.truncate(n);
    }

    write_auctions(&matched, format, now_ts)?;

    if !quiet && format == OutputFormat::Table {
        eprintln!(
            "Showing {}/{} matching auctions ({} total items; {} fetched{}) in {:.0}ms",
            matched.len(),
            total_matched,
            total_items,
            total_fetched,
            if from_cache { ", cached" } else { "" },
            start.elapsed().as_secs_f64() * 1000.0
        );
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_listings<S: AuctionSource>(
    engine: &FetchEngine<S>,
    site: Site,
    args: &ListingsArgs,
    policy: CachePolicy,
    concurrency: usize,
    format: OutputFormat,
    quiet: bool,
) -> Result<()> {
    let start = Instant::now();
    let resolve_now_ts = Utc::now().timestamp();
    let show_closed = if args.past {
        ShowClosed::Closed
    } else {
        ShowClosed::Open
    };

    let targets = resolve_targets(
        engine,
        site,
        &args.auctions,
        args.all,
        args.past,
        args.filter.affiliate.as_deref(),
        args.filter.state.as_deref(),
        args.filter.city.as_deref(),
        args.filter.ending_within,
        args.max_auctions,
        policy,
        resolve_now_ts,
    )
    .await?;

    if targets.is_empty() {
        anyhow::bail!(
            "No auctions matched. Pass --auction <ID>, --all, or a location filter like --city Phoenix."
        );
    }

    let report = fetch_with_progress(
        engine,
        targets,
        FetchOptions {
            concurrency,
            cache_policy: policy,
            show_closed,
        },
        format,
        quiet,
    )
    .await;

    let now_ts = Utc::now().timestamp();
    let filter = args.filter.to_filter(!args.past).compile()?;
    let filtered = filter.apply(report.listings, now_ts, args.sort.into(), args.limit);

    write_listings(&filtered, format, now_ts, args.urls)?;
    print_fetch_footer(
        &report.stats,
        &report.errors,
        filtered.len(),
        start.elapsed(),
        format,
        quiet,
    );

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_search<S: AuctionSource>(
    engine: &FetchEngine<S>,
    site: Site,
    pipeline: &EnrichmentPipeline,
    args: &SearchArgs,
    policy: CachePolicy,
    concurrency: usize,
    format: OutputFormat,
    quiet: bool,
) -> Result<()> {
    let start = Instant::now();
    let resolve_now_ts = Utc::now().timestamp();

    let needs_local = args.local
        || !engine.source().supports_remote_search()
        || args.past
        || args.filter.regex
        || !args.filter.exclude.is_empty()
        || args.filter.category.is_some()
        || args.filter.affiliate.is_some()
        || args.filter.state.is_some()
        || args.filter.city.is_some()
        || args.filter.min_bid.is_some()
        || args.filter.max_bid.is_some()
        || args.filter.max_all_in.is_some()
        || args.filter.min_retail.is_some()
        || args.filter.min_discount.is_some()
        || args.filter.min_spread.is_some()
        || args.filter.min_bids.is_some()
        || args.filter.max_bids.is_some()
        || args.filter.no_bids
        || args.filter.has_retail
        || args.filter.no_reserve
        || args.filter.exclude_damaged
        || args.filter.condition.is_some()
        || args.filter.ending_within.is_some()
        || args.max_auctions.is_some()
        || args.limit > 200
        || !matches!(args.sort, cli::ListingSortArg::Ending);

    let mut filter_args = args.filter.clone();
    filter_args.query = Some(args.search_query.clone());
    let compiled = filter_args.to_filter(!args.past).compile()?;

    if !needs_local {
        let per_page = args.limit.clamp(50, 200) as u32;
        let mut resp = engine
            .source()
            .search_items_remote(&args.search_query, 1, per_page)
            .await?;
        pipeline.enrich_all(&mut resp.items);

        let now_ts = Utc::now().timestamp();
        let matched = compiled.apply(resp.items, now_ts, args.sort.into(), Some(args.limit));
        write_listings(&matched, format, now_ts, args.urls)?;

        if !quiet && format == OutputFormat::Table {
            eprintln!(
                "Remote search: showing {} of {} matches in {:.0}ms (tip: add --local for full regex/retail/location scan)",
                matched.len(),
                resp.total,
                start.elapsed().as_secs_f64() * 1000.0
            );
        }
        return Ok(());
    }

    let targets = resolve_targets(
        engine,
        site,
        &[],
        true,
        args.past,
        args.filter.affiliate.as_deref(),
        args.filter.state.as_deref(),
        args.filter.city.as_deref(),
        args.filter.ending_within,
        args.max_auctions,
        policy,
        resolve_now_ts,
    )
    .await?;

    let show_closed = if args.past {
        ShowClosed::Closed
    } else {
        ShowClosed::Open
    };
    let report = fetch_with_progress(
        engine,
        targets,
        FetchOptions {
            concurrency,
            cache_policy: policy,
            show_closed,
        },
        format,
        quiet,
    )
    .await;

    let now_ts = Utc::now().timestamp();
    let matched = compiled.apply(report.listings, now_ts, args.sort.into(), Some(args.limit));
    write_listings(&matched, format, now_ts, args.urls)?;
    print_fetch_footer(
        &report.stats,
        &report.errors,
        matched.len(),
        start.elapsed(),
        format,
        quiet,
    );

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_deals<S: AuctionSource>(
    engine: &FetchEngine<S>,
    site: Site,
    args: &DealsArgs,
    policy: CachePolicy,
    concurrency: usize,
    format: OutputFormat,
    quiet: bool,
) -> Result<()> {
    let start = Instant::now();
    let resolve_now_ts = Utc::now().timestamp();

    let targets = resolve_targets(
        engine,
        site,
        &args.auctions,
        true,
        false,
        args.filter.affiliate.as_deref(),
        args.filter.state.as_deref(),
        args.filter.city.as_deref(),
        args.filter.ending_within,
        args.max_auctions,
        policy,
        resolve_now_ts,
    )
    .await?;

    if targets.is_empty() {
        anyhow::bail!("No open auctions matched the given filters.");
    }

    let report = fetch_with_progress(
        engine,
        targets,
        FetchOptions {
            concurrency,
            cache_policy: policy,
            show_closed: ShowClosed::Open,
        },
        format,
        quiet,
    )
    .await;

    let now_ts = Utc::now().timestamp();
    let mut filter = args.filter.to_filter(true);
    if !args.include_no_retail {
        filter.has_retail = true;
    }
    if !args.include_damaged {
        filter.exclude_damaged = true;
    }
    let compiled = filter.compile()?;
    let deals = compiled.apply(report.listings, now_ts, args.sort.into(), Some(args.limit));

    write_listings(&deals, format, now_ts, args.urls)?;
    print_fetch_footer(
        &report.stats,
        &report.errors,
        deals.len(),
        start.elapsed(),
        format,
        quiet,
    );

    Ok(())
}

async fn run_item<S: AuctionSource>(
    engine: &FetchEngine<S>,
    site: Site,
    args: &ItemArgs,
    tax_rate: Option<f64>,
    format: OutputFormat,
) -> Result<()> {
    let (item_id, url_auction_id) = site.parse_item_ref(&args.item)?;
    let auction_id = args.auction.or(url_auction_id).unwrap_or(0);
    let detail = engine
        .fetch_item_detail(item_id, auction_id, tax_rate)
        .await?;
    write_item_detail(&detail, format, args.history)?;
    Ok(())
}

#[derive(Debug, Serialize)]
struct WatchEvent {
    timestamp: String,
    kind: &'static str,
    auction_id: u64,
    item_id: u64,
    lot_number: String,
    old_bid: Option<f64>,
    new_bid: f64,
    all_in_cost: f64,
    retail_price: Option<f64>,
    bid_count: u32,
    ends_in: String,
    title: String,
    url: String,
}

struct WatchWriter {
    format: OutputFormat,
    json_started: bool,
    csv_started: bool,
}

impl WatchWriter {
    fn new(format: OutputFormat) -> Self {
        Self {
            format,
            json_started: false,
            csv_started: false,
        }
    }

    fn write_events(&mut self, events: &[WatchEvent]) -> Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        let stdout = io::stdout();
        let mut out = stdout.lock();
        match self.format {
            OutputFormat::Jsonl => {
                for ev in events {
                    serde_json::to_writer(&mut out, ev)?;
                    writeln!(out)?;
                }
            }
            OutputFormat::Json => {
                for ev in events {
                    if !self.json_started {
                        writeln!(out, "[")?;
                        self.json_started = true;
                    } else {
                        writeln!(out, ",")?;
                    }
                    serde_json::to_writer_pretty(&mut out, ev)?;
                }
            }
            OutputFormat::Csv => {
                let mut wtr = csv::Writer::from_writer(&mut out);
                if !self.csv_started {
                    wtr.write_record([
                        "timestamp",
                        "kind",
                        "auction_id",
                        "item_id",
                        "lot_number",
                        "old_bid",
                        "new_bid",
                        "all_in_cost",
                        "retail_price",
                        "bid_count",
                        "ends_in",
                        "title",
                        "url",
                    ])?;
                    self.csv_started = true;
                }
                for ev in events {
                    wtr.write_record([
                        ev.timestamp.clone(),
                        ev.kind.to_string(),
                        ev.auction_id.to_string(),
                        ev.item_id.to_string(),
                        ev.lot_number.clone(),
                        ev.old_bid.map(|v| format!("{v:.2}")).unwrap_or_default(),
                        format!("{:.2}", ev.new_bid),
                        format!("{:.2}", ev.all_in_cost),
                        ev.retail_price
                            .map(|v| format!("{v:.2}"))
                            .unwrap_or_default(),
                        ev.bid_count.to_string(),
                        ev.ends_in.clone(),
                        ev.title.clone(),
                        ev.url.clone(),
                    ])?;
                }
                wtr.flush()?;
            }
            OutputFormat::Table => {
                for ev in events {
                    let delta = match ev.old_bid {
                        Some(old) => format!("${old:.2} -> ${:.2}", ev.new_bid),
                        None => format!("NEW ${:.2}", ev.new_bid),
                    };
                    writeln!(
                        out,
                        "[{}] [{}] auc:{} lot:{} {} (all-in ${:.2}, {} bids, ends {}) | {}",
                        ev.timestamp,
                        ev.kind,
                        ev.auction_id,
                        ev.lot_number,
                        delta,
                        ev.all_in_cost,
                        ev.bid_count,
                        ev.ends_in,
                        truncate(&ev.title, 60)
                    )?;
                }
            }
        }
        out.flush()?;
        Ok(())
    }

    fn finish(&mut self) -> Result<()> {
        if self.format != OutputFormat::Json {
            return Ok(());
        }
        let stdout = io::stdout();
        let mut out = stdout.lock();
        if self.json_started {
            writeln!(out)?;
            writeln!(out, "]")?;
        } else {
            writeln!(out, "[]")?;
        }
        out.flush()?;
        Ok(())
    }
}

async fn run_watch<S: AuctionSource>(
    engine: &FetchEngine<S>,
    site: Site,
    args: &WatchArgs,
    concurrency: usize,
    format: OutputFormat,
    quiet: bool,
) -> Result<()> {
    let compiled = args.filter.to_filter(true).compile()?;
    let mut prev_state: HashMap<u64, (f64, u32)> = HashMap::new();
    let mut writer = WatchWriter::new(format);
    let mut iter_count = 0usize;
    let mut seeded = false;

    loop {
        iter_count += 1;
        let now_ts = Utc::now().timestamp();
        let targets = match resolve_targets(
            engine,
            site,
            &args.auctions,
            true,
            false,
            args.filter.affiliate.as_deref(),
            args.filter.state.as_deref(),
            args.filter.city.as_deref(),
            args.filter.ending_within,
            Some(args.max_auctions),
            CachePolicy::Refresh,
            now_ts,
        )
        .await
        {
            Ok(targets) => targets,
            Err(err) => {
                if !quiet {
                    eprintln!("Warning: watch poll failed: {err}");
                }
                if args.iterations > 0 && iter_count >= args.iterations {
                    break;
                }
                tokio::select! {
                    _ = tokio::time::sleep(args.interval) => {}
                    _ = tokio::signal::ctrl_c() => {
                        if !quiet {
                            eprintln!("Watch stopped.");
                        }
                        break;
                    }
                }
                continue;
            }
        };

        let report = engine
            .fetch_listings(
                targets,
                &FetchOptions {
                    concurrency,
                    cache_policy: CachePolicy::Refresh,
                    show_closed: ShowClosed::Open,
                },
                |_| {},
            )
            .await;

        if report.stats.auctions_requested > 0 && report.stats.auctions_succeeded == 0 {
            if !quiet {
                for err in &report.errors {
                    eprintln!(
                        "Warning: watch fetch failed for auction {}: {}",
                        err.auction_id, err.message
                    );
                }
            }
            if args.iterations > 0 && iter_count >= args.iterations {
                break;
            }
            tokio::select! {
                _ = tokio::time::sleep(args.interval) => {}
                _ = tokio::signal::ctrl_c() => {
                    if !quiet {
                        eprintln!("Watch stopped.");
                    }
                    break;
                }
            }
            continue;
        }

        let now_ts = Utc::now().timestamp();
        let matched = compiled.apply(report.listings, now_ts, ListingSort::EndingSoon, None);

        if !seeded {
            if !quiet {
                eprintln!(
                    "[{}] Watching {} matching listing(s) across {} auction(s) every {} (Ctrl-C to stop)...",
                    Utc::now().format("%H:%M:%S"),
                    matched.len(),
                    report.stats.auctions_succeeded,
                    humantime::format_duration(args.interval)
                );
            }
            prev_state.clear();
            for it in &matched {
                prev_state.insert(it.id, (it.effective_bid(), it.bid_count));
            }
            if format == OutputFormat::Table && !matched.is_empty() {
                write_listings(&matched[..matched.len().min(20)], format, now_ts, false)?;
            }
            seeded = true;
        } else {
            let mut events = Vec::new();
            for it in &matched {
                let new_bid = it.effective_bid();
                match prev_state.get(&it.id) {
                    None => {
                        events.push(make_watch_event("new_listing", None, it, now_ts));
                    }
                    Some(&(old_bid, old_bids)) => {
                        if (new_bid - old_bid).abs() > 0.001 || it.bid_count != old_bids {
                            events.push(make_watch_event("bid_change", Some(old_bid), it, now_ts));
                        }
                    }
                }
            }
            let matched_ids: HashSet<u64> = matched.iter().map(|it| it.id).collect();
            prev_state.retain(|id, _| matched_ids.contains(id));
            for it in &matched {
                prev_state.insert(it.id, (it.effective_bid(), it.bid_count));
            }
            writer.write_events(&events)?;
        }

        if args.iterations > 0 && iter_count >= args.iterations {
            break;
        }

        tokio::select! {
            _ = tokio::time::sleep(args.interval) => {}
            _ = tokio::signal::ctrl_c() => {
                if !quiet {
                    eprintln!("Watch stopped.");
                }
                break;
            }
        }
    }

    writer.finish()?;
    Ok(())
}

fn make_watch_event(
    kind: &'static str,
    old_bid: Option<f64>,
    it: &Listing,
    now_ts: i64,
) -> WatchEvent {
    WatchEvent {
        timestamp: Utc::now().format("%H:%M:%S").to_string(),
        kind,
        auction_id: it.auction_id,
        item_id: it.id,
        lot_number: it.lot_number.clone(),
        old_bid,
        new_bid: it.effective_bid(),
        all_in_cost: it.all_in_cost,
        retail_price: it.retail_price,
        bid_count: it.bid_count,
        ends_in: format_remaining(it.seconds_remaining(now_ts)),
        title: it.title.clone(),
        url: it.url.clone(),
    }
}

async fn run_locations<S: AuctionSource>(
    engine: &FetchEngine<S>,
    args: &LocationsArgs,
    policy: CachePolicy,
    format: OutputFormat,
    quiet: bool,
) -> Result<()> {
    let (auctions, _) = engine.fetch_auctions(false, policy).await?;
    let state_uc = args.state.as_deref().map(|s| s.trim().to_ascii_uppercase());
    let kw_lc = args.keyword.as_deref().map(str::to_ascii_lowercase);

    let mut by_loc: BTreeMap<String, LocationSummary> = BTreeMap::new();
    for a in auctions {
        if a.status != AuctionStatus::Open || a.item_count == 0 {
            continue;
        }
        let name = if a.affiliate_name.is_empty() {
            a.location_label()
        } else {
            a.affiliate_name.clone()
        };
        if let Some(ref st) = state_uc
            && a.state != *st
        {
            continue;
        }
        if let Some(ref kw) = kw_lc
            && !name.to_ascii_lowercase().contains(kw)
            && !a.city.to_ascii_lowercase().contains(kw)
        {
            continue;
        }

        let entry = by_loc
            .entry(name.clone())
            .or_insert_with(|| LocationSummary {
                name,
                state: a.state.clone(),
                city: a.city.clone(),
                open_auctions: 0,
                open_items: 0,
            });
        if entry.city.is_empty() && !a.city.is_empty() {
            entry.city = a.city.clone();
        }
        if entry.state.is_empty() && !a.state.is_empty() {
            entry.state = a.state.clone();
        }
        entry.open_auctions += 1;
        entry.open_items += a.item_count;
    }

    let mut list: Vec<LocationSummary> = by_loc.into_values().collect();
    list.sort_by(|a, b| {
        b.open_items
            .cmp(&a.open_items)
            .then_with(|| a.name.cmp(&b.name))
    });

    write_locations(&list, format)?;
    if !quiet && format == OutputFormat::Table {
        let total_items: u64 = list.iter().map(|l| u64::from(l.open_items)).sum();
        eprintln!(
            "{} active warehouse location(s), {} total open items",
            list.len(),
            total_items
        );
    }

    Ok(())
}

async fn run_categories<S: AuctionSource>(
    engine: &FetchEngine<S>,
    policy: CachePolicy,
    format: OutputFormat,
) -> Result<()> {
    let mut cats = engine.fetch_categories(policy).await?;
    cats.sort_by_key(|a| a.name.to_ascii_lowercase());
    write_categories(&cats, format)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn resolve_targets<S: AuctionSource>(
    engine: &FetchEngine<S>,
    site: Site,
    explicit_auctions: &[String],
    all: bool,
    past: bool,
    affiliate: Option<&str>,
    state: Option<&str>,
    city: Option<&str>,
    ending_within: Option<Duration>,
    max_auctions: Option<usize>,
    policy: CachePolicy,
    now_ts: i64,
) -> Result<Vec<AuctionTarget>> {
    if !explicit_auctions.is_empty() {
        let ids: Vec<u64> = explicit_auctions
            .iter()
            .map(|s| site.parse_auction_ref(s))
            .collect::<auction_core::Result<Vec<_>>>()?;

        let mut by_id: HashMap<u64, Auction> = HashMap::new();
        if let CachePolicy::Ttl(_) = policy
            && let Some(auctions) = engine.get_cached_auctions(past, Duration::from_secs(3600))
        {
            for a in auctions {
                by_id.insert(a.id, a);
            }
        }

        return Ok(ids
            .into_iter()
            .map(|id| match by_id.get(&id) {
                Some(a) => AuctionTarget::from(a),
                None => AuctionTarget::by_id(id),
            })
            .collect());
    }

    let has_loc_filter =
        affiliate.is_some() || state.is_some() || city.is_some() || ending_within.is_some();
    if !all && !has_loc_filter && !past {
        return Ok(Vec::new());
    }

    let (auctions, _) = engine.fetch_auctions(past, policy).await?;
    let filter = AuctionFilter {
        status: if past {
            None
        } else {
            Some(AuctionStatus::Open)
        },
        affiliate: affiliate.map(str::to_string),
        state: state.map(str::to_string),
        city: city.map(str::to_string),
        keyword: None,
        min_items: Some(1),
        ending_within: None,
        lots_may_end_within: ending_within,
        include_empty: false,
    };

    let sort = if past {
        AuctionSort::EndedRecently
    } else {
        AuctionSort::EndingSoon
    };
    let mut matched = filter.apply(auctions, now_ts, sort);
    if let Some(max) = max_auctions {
        matched.truncate(max);
    }

    Ok(matched.iter().map(AuctionTarget::from).collect())
}

async fn fetch_with_progress<S: AuctionSource>(
    engine: &FetchEngine<S>,
    targets: Vec<AuctionTarget>,
    options: FetchOptions,
    format: OutputFormat,
    quiet: bool,
) -> FetchReport {
    let show_bar = !quiet
        && format == OutputFormat::Table
        && targets.len() > 1
        && std::io::stderr().is_terminal();
    let pb = if show_bar {
        let bar = ProgressBar::with_draw_target(
            Some(targets.len() as u64),
            ProgressDrawTarget::stderr_with_hz(15),
        );
        bar.set_style(
            ProgressStyle::with_template(
                "{spinner:.cyan} [{elapsed_precise}] [{bar:30.cyan/blue}] {pos}/{len} auctions ({msg})",
            )
            .unwrap()
            .progress_chars("=> "),
        );
        Some(bar)
    } else {
        None
    };

    let mut running_items = 0usize;
    let report = engine
        .fetch_listings(targets, &options, |p| {
            running_items += p.items_in_auction;
            if let Some(ref bar) = pb {
                bar.set_position(p.completed_auctions as u64);
                bar.set_message(format!("{running_items} items"));
            }
        })
        .await;

    if let Some(bar) = pb {
        bar.finish_and_clear();
    }

    report
}

fn print_fetch_footer(
    stats: &FetchStats,
    errors: &[AuctionFetchError],
    shown: usize,
    total_elapsed: Duration,
    format: OutputFormat,
    quiet: bool,
) {
    if quiet {
        return;
    }

    for err in errors {
        eprintln!(
            "Warning: failed to fetch auction {}: {}",
            err.auction_id, err.message
        );
    }

    if format == OutputFormat::Table {
        eprintln!(
            "Showing {}/{} listings from {}/{} auctions ({} cached, {} live) in {:.2}s ({:.0} items/s)",
            shown,
            stats.total_listings,
            stats.auctions_succeeded,
            stats.auctions_requested,
            stats.cache_hits,
            stats.network_fetches,
            total_elapsed.as_secs_f64(),
            stats.items_per_sec(),
        );
    }
}

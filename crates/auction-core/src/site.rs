use crate::error::{AuctionError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Site {
    Bidrl,
    AuctionNation,
    LocalAuctions,
    MacBid,
    ValleyBids,
}

impl Site {
    pub const ALL: [Self; 5] = [
        Self::AuctionNation,
        Self::MacBid,
        Self::LocalAuctions,
        Self::ValleyBids,
        Self::Bidrl,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Bidrl => "bidrl",
            Self::AuctionNation => "auction-nation",
            Self::LocalAuctions => "local-auctions",
            Self::MacBid => "mac-bid",
            Self::ValleyBids => "valley-bids",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Bidrl => "BidRL",
            Self::AuctionNation => "Auction Nation",
            Self::LocalAuctions => "LocalAuctions",
            Self::MacBid => "MAC.BID",
            Self::ValleyBids => "Valley Bids",
        }
    }

    pub fn base_url(self) -> &'static str {
        match self {
            Self::Bidrl => "https://www.bidrl.com",
            Self::AuctionNation => "https://online.auctionnation.com",
            Self::LocalAuctions => "https://online.localauctions.com",
            Self::MacBid => "https://api.macdiscount.com",
            Self::ValleyBids => "https://valleybids.com",
        }
    }

    pub fn home_url(self) -> &'static str {
        match self {
            Self::AuctionNation => "https://auctionnation.com",
            Self::LocalAuctions => "https://localauctions.com",
            Self::MacBid => "https://www.mac.bid",
            Self::Bidrl | Self::ValleyBids => self.base_url(),
        }
    }

    pub fn notes(self) -> &'static str {
        match self {
            Self::Bidrl => "Premium and fees vary by affiliate; no Phoenix location listed",
            Self::AuctionNation => "15% premium; Phoenix, Peoria, Sunny Slope, Deer Valley",
            Self::LocalAuctions => {
                "15% premium; Phoenix-area sellers including Hanns (-l hanns) and Fara (-l fara)"
            }
            Self::MacBid => "15% premium + $3 per lot; nationwide, use --state AZ for Phoenix/Mesa",
            Self::ValleyBids => "15% premium; one Phoenix warehouse; no retail prices published",
        }
    }

    pub fn default_concurrency(self) -> usize {
        match self {
            Self::Bidrl => 24,
            _ => 8,
        }
    }

    fn domain(self) -> &'static str {
        match self {
            Self::Bidrl => "bidrl.com",
            Self::AuctionNation => "auctionnation.com",
            Self::LocalAuctions => "localauctions.com",
            Self::MacBid => "mac.bid",
            Self::ValleyBids => "valleybids.com",
        }
    }

    pub fn from_url(input: &str) -> Option<Self> {
        let (_, rest) = input.trim().split_once("://")?;
        let host = rest
            .split(['/', '?', '#', ':'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        Self::ALL.into_iter().find(|site| {
            let domain = site.domain();
            host == domain || host.ends_with(&format!(".{domain}"))
        })
    }

    fn reject_other_site(self, input: &str) -> Result<()> {
        match Self::from_url(input) {
            Some(other) if other != self => Err(AuctionError::InvalidReference(format!(
                "'{input}' is a {} URL; rerun with --site {}",
                other.name(),
                other.id()
            ))),
            _ => Ok(()),
        }
    }

    pub fn parse_auction_ref(self, input: &str) -> Result<u64> {
        let trimmed = input.trim();
        self.reject_other_site(trimmed)?;
        trimmed
            .parse()
            .ok()
            .or_else(|| id_after(trimmed, "/auction/"))
            .ok_or_else(|| {
                AuctionError::InvalidReference(format!("could not parse auction ID from '{input}'"))
            })
    }

    pub fn parse_item_ref(self, input: &str) -> Result<(u64, Option<u64>)> {
        let trimmed = input.trim();
        self.reject_other_site(trimmed)?;
        let item_id = trimmed.parse().ok().or_else(|| match self {
            Self::MacBid => id_after(trimmed, "/lot/"),
            Self::ValleyBids => trimmed
                .split_once("/items/")
                .or_else(|| trimmed.split_once("?lot="))
                .and_then(|(_, uuid)| uuid_prefix_id(uuid)),
            _ => id_after(trimmed, "/item/"),
        });
        item_id
            .map(|id| (id, id_after(trimmed, "/auction/")))
            .ok_or_else(|| {
                AuctionError::InvalidReference(format!("could not parse item ID from '{input}'"))
            })
    }
}

fn id_after(input: &str, marker: &str) -> Option<u64> {
    let (_, after) = input.split_once(marker)?;
    let segment = after.split(['/', '?', '#']).next()?;
    segment.rsplit('-').next()?.parse().ok()
}

pub(crate) fn uuid_prefix_id(uuid: &str) -> Option<u64> {
    let (first, rest) = uuid.split_once('-')?;
    let second = rest.split('-').next()?;
    (first.len() == 8 && second.len() == 4)
        .then(|| u64::from_str_radix(&format!("{first}{second}"), 16).ok())
        .flatten()
}

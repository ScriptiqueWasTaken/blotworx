//! EM2 PC ItemManager. CLB v6 in ApprenticeGlobal.pak (DEM2 PC 0x9843c7).
//! Lua registrations 0x985262 (SetCurrencyMax), 0x985404 (GiveCollectible),
//! and 0x98541a (GiveCollectibleNoPopup).
//! Cross-platform record layouts corroborated by Wii U ItemManager::FillCollectibleData.
use anyhow::{Context, Result, ensure};
use super::collectibles;

pub(super) const CURRENCIES: [&str; 4] = ["ETicket", "ScrapMetal", "Pins", "Cloth"];

#[derive(serde::Serialize)]
struct Record {
    kind: String,
    name: String,
    icon: String,
    value: Option<u32>,
    reference: Option<String>,
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8]> {
        let bytes = self.0.get(..length).context("Truncated EM2 CLB")?;
        self.0 = &self.0[length..];
        Ok(bytes)
    }

    fn word(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?))
    }

    fn count(&mut self, minimum_size: usize) -> Result<usize> {
        let count = self.word()? as usize;
        ensure!(count <= self.0.len() / minimum_size, "Invalid EM2 CLB count {count}");
        Ok(count)
    }

    fn text(&mut self) -> Result<String> {
        let header = self.take(2)?;
        let size = usize::from(header[0]);
        let length = usize::from(header[1]);
        ensure!(size == (length + 2).next_multiple_of(4), "Invalid EM2 CLB string size");
        let field = self.take(size - 2)?;
        if length == 0 { return Ok(String::new()); }
        ensure!(field[length - 1] == 0, "Unterminated EM2 CLB string");
        Ok(std::str::from_utf8(&field[..length - 1])?.into())
    }
}

pub(super) struct State {
    records: Vec<Record>,
    ownership: collectibles::State,
    currency_items: Vec<(i32, String, u16)>,
    maxima: [Option<i32>; 4],
    currency: [i32; 4],
    equipped_costume: String,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct Checkpoint {
    maxima: [Option<i32>; 4],
    currency: [i32; 4],
    owned: Vec<(String, i32)>,
    #[serde(default)]
    equipped_costume: String,
}

impl State {
    pub(super) fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            maxima: self.maxima,
            currency: self.currency,
            owned: self.ownership.entries.iter().filter(|entry| entry.count > 0)
                .map(|entry| (entry.name.clone(), entry.count)).collect(),
            equipped_costume: self.equipped_costume.clone(),
        }
    }

    pub(super) fn restore_checkpoint(&mut self, checkpoint: &Checkpoint) -> Result<()> {
        let owned: std::collections::HashMap<_, _> = checkpoint.owned.iter()
            .map(|(name, count)| (name.as_str(), *count)).collect();
        ensure!(
            owned.keys().all(|name| self.records.iter().any(|record| record.name == *name)),
            "Saved EM2 collectible is absent from the current item database"
        );
        self.maxima = checkpoint.maxima;
        self.currency = checkpoint.currency;
        self.equipped_costume = checkpoint.equipped_costume.clone();
        for entry in &mut self.ownership.entries {
            entry.count = owned.get(entry.name.as_str()).copied().unwrap_or(0);
        }
        self.ownership.notifications.clear();
        Ok(())
    }

    pub(super) fn current_costume(&self) -> &str {
        &self.equipped_costume
    }

    pub(super) fn set_costume(&mut self, name: &str) {
        self.equipped_costume = name.to_owned();
    }

    pub fn load(bytes: &[u8]) -> Result<Self> {
        let mut reader = Reader(bytes);
        ensure!(reader.word()? == 6, "Unsupported EM2 CLB version");
        let mut records = Vec::new();
        let mut unique = std::collections::HashSet::new();
        for _ in 0..reader.count(12)? {
            let kind = reader.text()?;
            let value = match kind.as_str() {
                "Quest_Object" | "Challenge_Object" | "CollectiblePin" => Some(reader.word()?),
                _ => None,
            };
            let reference = match kind.as_str() {
                "CollectiblePin" | "Film" | "Cartoon" | "Concept_Art" => Some(reader.text()?),
                _ => None,
            };
            let name = reader.text()?;
            let icon = reader.text()?;
            ensure!(unique.insert(name.clone()), "Duplicate collectible {name}");
            records.push(Record { kind, name, icon, value, reference });
        }
        let mut currency_items = Vec::new();
        for _ in 0..reader.count(12)? {
            let count = reader.word()? as i32;
            let name = reader.text()?;
            let code = u16::from_le_bytes(reader.take(4)?[..2].try_into()?);
            currency_items.push((count, name, code));
        }
        ensure!(reader.0.is_empty(), "Unconsumed EM2 CLB data");
        let ownership = collectibles::State::new(records.iter().map(|record| collectibles::Entry {
            kind: record.kind.clone(), name: record.name.clone(), icon: record.icon.clone(), count: 0,
        }).collect());
        Ok(Self { records, ownership, currency_items, maxima: Default::default(), currency: [0; 4], equipped_costume: String::new() })
    }

    /// PC 0x97f710 resolves the name at 0x97f370 and writes the cap
    /// directly (0x97f769), with no adjustment to the current balance.
    pub fn set_currency_max(&mut self, currency: &str, max: i32) -> Result<()> {
        let index = Self::currency_index(currency)?;
        self.maxima[index] = Some(max);
        Ok(())
    }

    fn currency_index(currency: &str) -> Result<usize> {
        CURRENCIES.iter().position(|&name| name == currency)
            .with_context(|| format!("Unknown EM2 currency {currency}"))
    }

    pub(super) fn currency(&self, name: &str) -> Result<i32> {
        Ok(self.currency[Self::currency_index(name)?])
    }

    /// PC 981140 clamps only to the upper cap, including on a ticket reset.
    pub(super) fn set_currency(&mut self, name: &str, value: i32) -> Result<()> {
        let index = Self::currency_index(name)?;
        self.currency[index] = self.maxima[index].map_or(value, |max| value.min(max));
        Ok(())
    }

    pub(super) fn add_currency(&mut self, name: &str, value: i32) -> Result<()> {
        self.set_currency(name, self.currency(name)?.wrapping_add(value))
    }

    pub(super) fn spend_currency(&mut self, name: &str, value: i32) -> Result<()> {
        self.set_currency(name, self.currency(name)?.wrapping_sub(value).max(0))
    }

    /// PC 982250 and 981250 look up the CLB row and add its count times the quantity.
    /// PC a4c120 maps SellItemType 10..13 to the currency slots in reverse order.
    pub(super) fn give_currency_item(&mut self, name: &str, quantity: i32) -> Result<()> {
        let Some(&(amount, _, code)) = self.currency_items.iter().find(|item| item.1 == name) else {
            return Ok(());
        };
        let Some(currency) = (10..=13).contains(&code).then(|| CURRENCIES[usize::from(13 - code)]) else {
            return Ok(());
        };
        self.add_currency(currency, amount.wrapping_mul(quantity))
    }

    pub fn has_collectible(&self, name: &str) -> bool {
        self.ownership.has(name)
    }

    pub fn can_obtain_collectible(&self, name: &str) -> bool {
        self.records.iter().find(|entry| entry.name == name).is_some_and(|record| {
            match record.kind.as_str() {
                "Quest_Object" | "Challenge_Object" => {
                    self.ownership.named_count(name) < i32::from(record.value.unwrap_or(0) as u8)
                }
                _ => !self.ownership.has(name),
            }
        })
    }

    pub fn obtain_collectible(&mut self, name: &str, popup: bool) -> Result<()> {
        let Some(record) = self.records.iter().find(|entry| entry.name == name) else {
            return Ok(());
        };
        match record.kind.as_str() {
            "Quest_Object" | "Challenge_Object" => {
                let count = self.ownership.named_count(name);
                let maximum = i32::from(record.value.unwrap_or(0) as u8);
                if count < maximum {
                    self.ownership.set_named_count(name, count + 1);
                }
                Ok(())
            }
            "CollectiblePin" => {
                if !self.ownership.has(name) {
                    self.ownership.set_owned(name, true, popup, false)?;
                    let _ = self.add_currency("Pins", 1);
                }
                Ok(())
            }
            // Costume records use the ordinary owned byte and pickup popup.
            // ItemManager::ObtainCollectible does not change the equipped model.
            "Film" | "Cartoon" | "Concept_Art" | "Costume" => {
                if !self.ownership.has(name) { self.ownership.set_owned(name, true, popup, false)?; }
                Ok(())
            }
            _ => {
                if !self.ownership.has(name) { let _ = self.ownership.set_owned(name, true, popup, false); }
                Ok(())
            }
        }
    }

    pub fn summary(&self) -> serde_json::Value {
        serde_json::json!({
            "currency_maxima": CURRENCIES.into_iter().zip(self.maxima).collect::<std::collections::BTreeMap<_, _>>(),
            "currency": CURRENCIES.into_iter().zip(self.currency).collect::<std::collections::BTreeMap<_, _>>(),
            "currency_items": self.currency_items.len(),
            "collectible_records": self.records.len(),
            "owned": self.ownership.entries.iter().filter(|entry| entry.count > 0)
                .map(|entry| entry.name.as_str()).collect::<Vec<_>>(),
            "pending_popups": self.ownership.notifications.len(),
        })
    }
}

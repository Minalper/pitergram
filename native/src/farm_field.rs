use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub fn path(dir: &Path, owner: i64) -> PathBuf {
    // Stable file discriminator, not encryption. Store only game counters.
    let tag = owner
        .to_le_bytes()
        .into_iter()
        .fold(0xcbf29ce484222325u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
        });
    dir.join(format!("farm-{tag:016x}.dat"))
}

#[derive(Debug, PartialEq)]
pub struct Field {
    pub coins: i32,
    pub seeds: i32,
    pub potatoes: i32,
    pub stage: i32, // empty, planted, then one step per watered day
    pub watered: i32,
}

impl Default for Field {
    fn default() -> Self {
        Self {
            coins: 0,
            seeds: 0,
            potatoes: 0,
            stage: 4,
            watered: 0,
        }
    }
}

impl Field {
    pub fn load(file: &Path) -> io::Result<Self> {
        use io::ErrorKind::{InvalidData, NotFound};
        match fs::symlink_metadata(file) {
            Err(e) if e.kind() == NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
            Ok(m) if !m.is_file() || m.len() > 64 => return Err(InvalidData.into()),
            _ => (),
        }
        let raw = fs::read_to_string(file)?;
        let mut parts = raw.split_whitespace();
        let mut next = || {
            parts
                .next()
                .and_then(|s| s.parse::<i32>().ok())
                .filter(|v| *v >= 0)
                .ok_or(InvalidData)
        };
        let f = Self {
            coins: next()?,
            seeds: next()?,
            potatoes: next()?,
            stage: next()?,
            watered: next()?,
        };
        if f.stage > 4 || parts.next().is_some() {
            return Err(InvalidData.into());
        }
        Ok(f)
    }

    pub fn save(&self, file: &Path) -> io::Result<()> {
        let tmp = file.with_extension(format!("tmp-{}", std::process::id()));
        let mut options = fs::OpenOptions::new();
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut out = options.create_new(true).write(true).open(&tmp)?;
        let result = writeln!(
            out,
            "{} {} {} {} {}",
            self.coins, self.seeds, self.potatoes, self.stage, self.watered
        )
        .and_then(|_| out.sync_all());
        drop(out);
        let result = result.and_then(|_| fs::rename(&tmp, file));
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }

    pub fn act(&mut self, action: &str, day: i32) -> bool {
        match action {
            "collect" if self.stage == 4 && self.potatoes <= i32::MAX - 3 => {
                self.stage = 0;
                self.potatoes += 3;
            }
            "sell" if self.potatoes > 0 && self.potatoes <= (i32::MAX - self.coins) / 2 => {
                self.coins += self.potatoes * 2;
                self.potatoes = 0;
            }
            "buy" if self.coins >= 2 && self.seeds < i32::MAX => {
                self.coins -= 2;
                self.seeds += 1;
            }
            "plant" if self.stage == 0 && self.seeds > 0 => {
                self.seeds -= 1;
                self.stage = 1;
            }
            "water" if (1..4).contains(&self.stage) && day > self.watered => {
                self.watered = day;
                self.stage += 1;
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_are_isolated_and_corruption_is_not_a_reset() {
        let dir = std::env::temp_dir().join(format!("farm-test-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let a = path(&dir, 12);
        let b = path(&dir, 13);
        let mut f = Field::load(&a).unwrap();
        assert!(f.act("collect", 1));
        f.save(&a).unwrap();
        assert!(f.act("sell", 1));
        f.save(&a).unwrap();
        assert_eq!(Field::load(&a).unwrap(), f);
        assert_eq!(Field::load(&b).unwrap(), Field::default());
        for bad in ["", "1 2 3 4", "-1 0 0 1 0", "1 2 3 5 0"] {
            std::fs::write(&a, bad).unwrap();
            assert!(Field::load(&a).is_err());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn harvest_requires_three_distinct_watered_days() {
        let mut f = Field::default();
        assert!(f.act("collect", 9));
        assert!(f.act("sell", 9));
        assert!(f.act("buy", 9));
        assert!(f.act("plant", 9));
        assert!(!f.act("plant", 9));
        assert!(f.act("water", 9));
        assert!(!f.act("water", 9));
        assert!(!f.act("water", 8));
        assert!(f.act("water", 20));
        assert!(!f.act("collect", 20));
        assert!(f.act("water", 21));
        assert!(f.act("collect", 21));
        assert!(!f.act("collect", 21));
        assert_eq!((f.coins, f.seeds, f.potatoes), (4, 0, 3));
        assert!(!f.act("plant", 21));
        assert!(f.act("buy", 21));
        assert!(f.act("buy", 21));
        assert!(!f.act("buy", 21));
    }
}

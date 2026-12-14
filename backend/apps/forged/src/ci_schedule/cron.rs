use jiff::Timestamp;

const BOUNDS: [(i64, i64); 5] = [(0, 59), (0, 23), (1, 31), (1, 12), (0, 6)];

pub(super) fn latest(
    expressions: &[String],
    first: Timestamp,
    mut last: Timestamp,
) -> Option<Timestamp> {
    let schedules = expressions
        .iter()
        .filter_map(|expression| Cron::parse(expression))
        .collect::<Vec<_>>();
    if schedules.is_empty() {
        return None;
    }
    while last >= first {
        if schedules.iter().any(|cron| cron.matches(last)) {
            return Some(last);
        }
        last -= super::MINUTE;
    }
    None
}

struct Cron([u64; 5]);

impl Cron {
    fn parse(expression: &str) -> Option<Self> {
        let mut fields = expression.split_whitespace();
        let mut masks = [0; 5];
        for (mask, (min, max)) in masks.iter_mut().zip(BOUNDS) {
            *mask = fields
                .next()?
                .split(',')
                .filter_map(|atom| atom_mask(atom.trim(), min, max))
                .fold(0, |mask, atom| mask | atom);
            if *mask == 0 {
                return None;
            }
        }
        fields.next().is_none().then_some(Self(masks))
    }

    fn matches(&self, at: Timestamp) -> bool {
        let at = jiff::tz::Offset::UTC.to_datetime(at);
        let values = [
            at.minute(),
            at.hour(),
            at.day(),
            at.month(),
            at.weekday().to_sunday_zero_offset(),
        ];
        self.0
            .iter()
            .zip(values)
            .all(|(mask, value)| mask & (1 << value) != 0)
    }
}

fn atom_mask(atom: &str, min: i64, max: i64) -> Option<u64> {
    let (atom, step) = match atom.split_once('/') {
        Some((atom, step)) => (atom, unsigned_decimal(step).filter(|step| *step > 0)?),
        None => (atom, 1),
    };
    let (first, last) = if atom == "*" {
        (min, max)
    } else if let Some((first, last)) = atom.split_once('-') {
        (unsigned_decimal(first)?, unsigned_decimal(last)?)
    } else {
        let value = unsigned_decimal(atom)?;
        // A positive step on a single value still matches only that value.
        (value, value)
    };
    if first < min || last > max || first > last {
        return None;
    }
    Some(
        (first..=last)
            .filter(|value| (value - first) % step == 0)
            .fold(0, |mask, value| mask | (1 << value)),
    )
}

fn unsigned_decimal(value: &str) -> Option<i64> {
    if value.is_empty() {
        return None;
    }
    // Use wrapping signed 64-bit decimal arithmetic on overflow.
    value.bytes().try_fold(0_i64, |number, digit| {
        digit.is_ascii_digit().then(|| {
            number
                .wrapping_mul(10)
                .wrapping_add(i64::from(digit - b'0'))
        })
    })
}

#[test]
fn schedules_use_utc_across_sunday_and_month_boundaries() {
    let at = "2026-02-01T08:00:00+08:00".parse().unwrap();
    let start = at - super::MINUTE;
    assert_eq!(latest(&["0 0 1 2 0".into()], start, at), Some(at));
    assert_eq!(latest(&["59 23 31 1 6".into()], start, at), Some(start));
}

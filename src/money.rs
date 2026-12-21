#[derive(Clone, Copy)]
enum Grouping {
    Western,
    Indian,
}

use Grouping::{Indian, Western};

#[derive(Clone, Copy)]
struct Currency {
    code: &'static str,
    name: &'static str,
    minor_digits: u32,
    prefix: &'static str,
    suffix: &'static str,
    decimal_separator: char,
    grouping_separator: Option<char>,
    grouping: Grouping,
}

pub fn is_supported(currency_code: &str) -> bool {
    currency(currency_code).is_some()
}

pub fn name(currency_code: &str) -> Option<&'static str> {
    currency(currency_code).map(|currency| currency.name)
}

pub fn format(currency_code: &str, amount_minor: i64) -> String {
    let amount = amount_minor.unsigned_abs();
    let sign = if amount_minor < 0 { "-" } else { "" };
    let Some(currency) = currency(currency_code) else {
        let whole = amount / 100;
        let fraction = amount % 100;
        return format!("{sign}{currency_code} {whole}.{fraction:02}");
    };

    let divisor = 10_u64.pow(currency.minor_digits);
    let whole = amount / divisor;
    let grouped = group(whole, currency.grouping_separator, currency.grouping);
    let number = if currency.minor_digits == 0 {
        grouped
    } else {
        let fraction = amount % divisor;
        format!(
            "{grouped}{}{fraction:0width$}",
            currency.decimal_separator,
            width = currency.minor_digits as usize,
        )
    };

    format!("{sign}{}{number}{}", currency.prefix, currency.suffix)
}

fn group(value: u64, separator: Option<char>, grouping: Grouping) -> String {
    let digits = value.to_string();
    let Some(separator) = separator else {
        return digits;
    };
    let first_group = match grouping {
        Grouping::Western => {
            let remainder = digits.len() % 3;
            if remainder == 0 { 3 } else { remainder }
        }
        Grouping::Indian if digits.len() > 3 => {
            let leading = digits.len() - 3;
            let remainder = leading % 2;
            if remainder == 0 { 2 } else { remainder }
        }
        Grouping::Indian => return digits,
    };

    let mut result = String::with_capacity(digits.len() + digits.len() / 3);
    result.push_str(&digits[..first_group]);
    let group_size = match grouping {
        Grouping::Western => 3,
        Grouping::Indian => 2,
    };
    let mut index = first_group;
    while index < digits.len() {
        result.push(separator);
        let remaining = digits.len() - index;
        let size = if matches!(grouping, Grouping::Indian) && remaining == 3 {
            3
        } else {
            group_size
        };
        result.push_str(&digits[index..index + size]);
        index += size;
    }
    result
}

static CURRENCIES: [Currency; 23] = [
    Currency {
        code: "USD",
        name: "$ Dollar (USD)",
        minor_digits: 2,
        prefix: "$",
        suffix: "",
        decimal_separator: '.',
        grouping_separator: Some(','),
        grouping: Western,
    },
    Currency {
        code: "EUR",
        name: "€ Euro (EUR)",
        minor_digits: 2,
        prefix: "",
        suffix: " €",
        decimal_separator: ',',
        grouping_separator: Some('.'),
        grouping: Western,
    },
    Currency {
        code: "CAD",
        name: "$ Canadian Dollar (CAD)",
        minor_digits: 2,
        prefix: "CA$",
        suffix: "",
        decimal_separator: '.',
        grouping_separator: Some(','),
        grouping: Western,
    },
    Currency {
        code: "INR",
        name: "₹ Indian Rupee (INR)",
        minor_digits: 2,
        prefix: "₹",
        suffix: "",
        decimal_separator: '.',
        grouping_separator: Some(','),
        grouping: Indian,
    },
    Currency {
        code: "GBP",
        name: "£ British Pound (GBP)",
        minor_digits: 2,
        prefix: "£",
        suffix: "",
        decimal_separator: '.',
        grouping_separator: Some(','),
        grouping: Western,
    },
    Currency {
        code: "UAH",
        name: "₴ Ukrainian Hryvnia (UAH)",
        minor_digits: 2,
        prefix: "₴",
        suffix: "",
        decimal_separator: ',',
        grouping_separator: Some('.'),
        grouping: Western,
    },
    Currency {
        code: "RUB",
        name: "₽ Russian Ruble (RUB)",
        minor_digits: 2,
        prefix: "₽",
        suffix: "",
        decimal_separator: ',',
        grouping_separator: Some('.'),
        grouping: Western,
    },
    Currency {
        code: "BYN",
        name: "Br Belarusian Ruble (BYN)",
        minor_digits: 2,
        prefix: "Br",
        suffix: "",
        decimal_separator: ',',
        grouping_separator: Some('.'),
        grouping: Western,
    },
    Currency {
        code: "IDR",
        name: "Rp Indonesian Rupiah (IDR)",
        minor_digits: 2,
        prefix: "Rp",
        suffix: "",
        decimal_separator: ',',
        grouping_separator: Some('.'),
        grouping: Western,
    },
    Currency {
        code: "NZD",
        name: "$ New Zealand Dollar (NZD)",
        minor_digits: 2,
        prefix: "NZ$",
        suffix: "",
        decimal_separator: '.',
        grouping_separator: Some(','),
        grouping: Western,
    },
    Currency {
        code: "VND",
        name: "₫ Vietnamese Dong (VND)",
        minor_digits: 0,
        prefix: "",
        suffix: " ₫",
        decimal_separator: ',',
        grouping_separator: Some('.'),
        grouping: Western,
    },
    Currency {
        code: "BRL",
        name: "R$ Brazilian Real (BRL)",
        minor_digits: 2,
        prefix: "R$",
        suffix: "",
        decimal_separator: ',',
        grouping_separator: Some('.'),
        grouping: Western,
    },
    Currency {
        code: "SGD",
        name: "S$ Singapore dollar (SGD)",
        minor_digits: 2,
        prefix: "S$",
        suffix: "",
        decimal_separator: '.',
        grouping_separator: Some(','),
        grouping: Western,
    },
    Currency {
        code: "PHP",
        name: "₱ Philippine peso (PHP)",
        minor_digits: 2,
        prefix: "₱",
        suffix: "",
        decimal_separator: '.',
        grouping_separator: Some(','),
        grouping: Western,
    },
    Currency {
        code: "AUD",
        name: "A$ Australian dollar (AUD)",
        minor_digits: 2,
        prefix: "A$",
        suffix: "",
        decimal_separator: '.',
        grouping_separator: Some(','),
        grouping: Western,
    },
    Currency {
        code: "MXN",
        name: "Mex$ Mexican Peso (MXN)",
        minor_digits: 2,
        prefix: "Mex$",
        suffix: "",
        decimal_separator: '.',
        grouping_separator: Some(','),
        grouping: Western,
    },
    Currency {
        code: "TRY",
        name: "₺ Türk lirası (TRY)",
        minor_digits: 2,
        prefix: "₺",
        suffix: "",
        decimal_separator: ',',
        grouping_separator: Some('.'),
        grouping: Western,
    },
    Currency {
        code: "TWD",
        name: "NT$ New Taiwan dollar (TWD)",
        minor_digits: 2,
        prefix: "NT$",
        suffix: "",
        decimal_separator: '.',
        grouping_separator: Some(','),
        grouping: Western,
    },
    Currency {
        code: "HUF",
        name: "Ft Hungarian Forint (HUF)",
        minor_digits: 2,
        prefix: "",
        suffix: " Ft",
        decimal_separator: ',',
        grouping_separator: None,
        grouping: Western,
    },
    Currency {
        code: "PLN",
        name: "zł Polish Zloty (PLN)",
        minor_digits: 2,
        prefix: "",
        suffix: " zł",
        decimal_separator: ',',
        grouping_separator: Some(' '),
        grouping: Western,
    },
    Currency {
        code: "COP",
        name: "Col$ Colombian Peso (COP)",
        minor_digits: 2,
        prefix: "Col$",
        suffix: "",
        decimal_separator: ',',
        grouping_separator: Some('.'),
        grouping: Western,
    },
    Currency {
        code: "MYR",
        name: "RM Malaysian Ringgit (MYR)",
        minor_digits: 2,
        prefix: "RM",
        suffix: "",
        decimal_separator: '.',
        grouping_separator: Some(','),
        grouping: Western,
    },
    Currency {
        code: "CLP",
        name: "CLP$ Chilean Peso (CLP)",
        minor_digits: 0,
        prefix: "CLP$",
        suffix: "",
        decimal_separator: ',',
        grouping_separator: Some('.'),
        grouping: Western,
    },
];

fn currency(code: &str) -> Option<&'static Currency> {
    CURRENCIES.iter().find(|currency| currency.code == code)
}

pub fn currencies() -> impl Iterator<Item = (&'static str, &'static str)> {
    CURRENCIES
        .iter()
        .map(|currency| (currency.code, currency.name))
}

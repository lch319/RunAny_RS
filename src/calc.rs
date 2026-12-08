//! 公式计算：把一个算术式（`1+2`、`2+3=`、`3*5`、`(1+2)*3`）算出来。
//!
//! 只做四则运算、括号、百分号和幂（`^`）。**不 eval 任何代码** ——
//! 输入来自用户选中的文本，随便 eval 太危险。

/// 计算结果（数字，或者除零这种错误）。
pub fn evaluate(input: &str) -> Result<f64, String> {
    let mut text = input.trim().to_string();
    // 末尾的等号（一个或多个）不算表达式的一部分：`2+3=` / `2+3==`
    while text.ends_with('=') || text.ends_with('＝') {
        text.pop();
        text = text.trim_end().to_string();
    }
    // 全角符号换成半角，中文输入法下写的也能算
    let text: String = text
        .chars()
        .map(|ch| match ch {
            '＋' => '+',
            '－' => '-',
            '＊' => '*',
            '／' => '/',
            '（' => '(',
            '）' => ')',
            '％' => '%',
            '．' => '.',
            '＾' => '^',
            other => other,
        })
        .collect();
    let chars: Vec<char> = text.chars().filter(|ch| !ch.is_whitespace()).collect();
    if chars.is_empty() {
        return Err("没有可计算的表达式".to_string());
    }
    let mut parser = Parser { chars: &chars, index: 0 };
    let value = parser.expr()?;
    if parser.index < parser.chars.len() {
        return Err(format!(
            "表达式里有多余的字符：{}",
            parser.chars[parser.index..].iter().collect::<String>()
        ));
    }
    if !value.is_finite() {
        return Err("结果不是有限数（除零？）".to_string());
    }
    Ok(value)
}

/// 算完之后的显示文本：整数不带小数点，小数最多留 10 位有效数字。
pub fn format_result(value: f64) -> String {
    if (value.round() - value).abs() < 1e-10 && value.abs() < 1e15 {
        return format!("{}", value.round() as i64);
    }
    let text = format!("{value:.10}");
    let text = text.trim_end_matches('0').trim_end_matches('.').to_string();
    text
}

/// 把「原式 = 结果」拼成要输出的一段（原式去掉尾部等号）。
pub fn answer(expression: &str) -> Result<String, String> {
    let value = evaluate(expression)?;
    let mut base = expression.trim().to_string();
    while base.ends_with('=') || base.ends_with('＝') {
        base.pop();
        base = base.trim_end().to_string();
    }
    Ok(format!("{base}={}", format_result(value)))
}

struct Parser<'a> {
    chars: &'a [char],
    index: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.index).copied()
    }

    fn eat(&mut self, ch: char) -> bool {
        if self.peek() == Some(ch) {
            self.index += 1;
            true
        } else {
            false
        }
    }

    /// 加减
    fn expr(&mut self) -> Result<f64, String> {
        let mut value = self.term()?;
        loop {
            if self.eat('+') {
                value += self.term()?;
            } else if self.eat('-') {
                value -= self.term()?;
            } else {
                return Ok(value);
            }
        }
    }

    /// 乘除（含取余）
    fn term(&mut self) -> Result<f64, String> {
        let mut value = self.power()?;
        loop {
            if self.eat('*') {
                value *= self.power()?;
            } else if self.eat('/') {
                let divisor = self.power()?;
                if divisor == 0.0 {
                    return Err("除数为 0".to_string());
                }
                value /= divisor;
            } else if self.eat('%') {
                let divisor = self.power()?;
                if divisor == 0.0 {
                    return Err("取余的除数为 0".to_string());
                }
                value %= divisor;
            } else {
                return Ok(value);
            }
        }
    }

    /// 幂（右结合：2^3^2 = 2^(3^2)）
    fn power(&mut self) -> Result<f64, String> {
        let base = self.unary()?;
        if self.eat('^') {
            let exponent = self.power()?;
            return Ok(base.powf(exponent));
        }
        Ok(base)
    }

    fn unary(&mut self) -> Result<f64, String> {
        if self.eat('-') {
            return Ok(-self.unary()?);
        }
        if self.eat('+') {
            return self.unary();
        }
        self.atom()
    }

    fn atom(&mut self) -> Result<f64, String> {
        if self.eat('(') {
            let value = self.expr()?;
            if !self.eat(')') {
                return Err("括号没配对".to_string());
            }
            return Ok(value);
        }
        let start = self.index;
        while let Some(ch) = self.peek() {
            if ch.is_ascii_digit() || ch == '.' {
                self.index += 1;
            } else {
                break;
            }
        }
        if start == self.index {
            return Err(format!(
                "这里要一个数字，读到的是「{}」",
                self.peek().map(String::from).unwrap_or_else(|| "结尾".to_string())
            ));
        }
        let number: String = self.chars[start..self.index].iter().collect();
        number
            .parse::<f64>()
            .map_err(|_| format!("认不出这个数字：{number}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_arithmetic() {
        assert_eq!(answer("1+2").unwrap(), "1+2=3");
        assert_eq!(answer("2+3=").unwrap(), "2+3=5");
        assert_eq!(answer("3*5").unwrap(), "3*5=15");
        assert_eq!(answer("(1+2)*3").unwrap(), "(1+2)*3=9");
        assert_eq!(answer("10/4").unwrap(), "10/4=2.5");
        assert_eq!(answer("2^10").unwrap(), "2^10=1024");
        assert_eq!(answer(" 7 - 2 ").unwrap(), "7 - 2=5");
    }

    #[test]
    fn full_width_and_percent() {
        assert_eq!(answer("（1＋2）＊3").unwrap(), "（1＋2）＊3=9");
        assert_eq!(format_result(evaluate("7%3").unwrap()), "1");
    }

    #[test]
    fn errors_are_readable() {
        assert!(evaluate("1/0").is_err());
        assert!(evaluate("1+").is_err());
        assert!(evaluate("(1+2").is_err());
        assert!(evaluate("abc").is_err());
    }
}

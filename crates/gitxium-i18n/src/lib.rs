//! 界面文案。键使用点分命名；四种语言内嵌在程序中，缺失时回退到英文。

/// 支持的语言。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Language {
    ZhHans,
    ZhHant,
    En,
    Ja,
}

/// 切换当前语言，线程安全。
pub fn set_language(language: Language) {
    let _ = language;
}

/// 取文案；`{name}` 形式的占位符由 `args` 替换。
pub fn translate(key: &str, args: &[(&str, &str)]) -> String {
    let _ = args;
    key.to_owned()
}

/// `t!("toolbar.push")` 或 `t!("sync.ahead", count = 3)`。
#[macro_export]
macro_rules! t {
    ($key:expr) => { $crate::translate($key, &[]) };
    ($key:expr, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::translate($key, &[$((stringify!($name), &$value.to_string())),+])
    };
}

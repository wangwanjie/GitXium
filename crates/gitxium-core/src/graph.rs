//! 提交图布局：把历史顺序转换为每行的泳道与连线。可随历史分批追加。

/// 一段连线：从本行顶部或圆点出发，到本行底部。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Edge {
    pub from: u16,
    pub to: u16,
    /// 颜色序号，界面按主题色板取模。
    pub color: u16,
    /// 起点是本行的提交圆点；否则为穿过本行的线。
    pub from_node: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphRow {
    pub lane: u16,
    pub color: u16,
    /// 是否有线从上一行接入圆点。
    pub has_child: bool,
    pub edges: Vec<Edge>,
    /// 本行占用的泳道数。
    pub width: u16,
}

/// 增量布局器。
#[derive(Debug, Clone, Default)]
pub struct GraphBuilder {}

impl GraphBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加一个提交并返回该行布局。
    pub fn push(&mut self, id: &str, parents: &[String]) -> GraphRow {
        let _ = (id, parents);
        GraphRow {
            width: 1,
            ..GraphRow::default()
        }
    }
}

//! Bounded document operations. No free-form scripts, shell arguments or paths from a model.
pub mod blender;
pub mod office;
use crate::cua::Target;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Model {
        name: String,
        parts: Vec<blender::Part>,
    },
    Font {
        scope: office::Scope,
        font: String,
    },
}
impl Operation {
    pub fn app(&self) -> &'static str {
        match self {
            Self::Model { .. } => "blender",
            Self::Font { .. } => "powerpoint",
        }
    }
    pub fn caption(&self) -> String {
        match self {
            Self::Model { name, parts } => {
                format!("在 Blender 新建 {name} · {} 个部件", parts.len())
            }
            Self::Font { scope, font } => {
                format!("把 PowerPoint {}的字体改为 {font}", scope.label())
            }
        }
    }
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Model { name, parts } => {
                ensure!(
                    !name.trim().is_empty()
                        && name.len() <= 36
                        && name
                            .chars()
                            .all(|c| c.is_alphanumeric() || " _-".contains(c)),
                    "无效的模型名称"
                );
                ensure!(
                    !parts.is_empty()
                        && parts.len() <= 32
                        && parts.iter().all(blender::Part::valid),
                    "模型超出单次建模范围，请减少部件或缩小尺寸"
                );
            }
            Self::Font { font, .. } => ensure!(
                !font.is_empty()
                    && font.len() <= 80
                    && font
                        .chars()
                        .all(|c| c.is_alphanumeric() || " -".contains(c)),
                "字体名无效"
            ),
        }
        Ok(())
    }
    pub async fn observe(&self, t: &Target) -> Result<Value> {
        self.validate()?;
        match self {
            Self::Model { .. } => blender::resolve(t).await,
            Self::Font { scope, font } => office::request(t, *scope, font, None).await,
        }
    }
    pub async fn execute(
        &self,
        t: &Target,
        expected: &Value,
        gate: &crate::session::Fence,
    ) -> Result<Value> {
        self.validate()?;
        match self {
            Self::Model { name, parts } => blender::create(name, parts, expected, gate).await,
            Self::Font { scope, font } => office::apply(t, *scope, font, expected, gate).await,
        }
    }
}

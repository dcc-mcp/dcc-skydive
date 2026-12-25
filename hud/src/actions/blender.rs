//! Convert a constrained assembly description into one additive, editable native mesh.
use crate::{cua::Target, session::Fence};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    f64::consts::TAU,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::time::timeout;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    Box,
    Cylinder,
    Cone,
    Sphere,
    Ring,
    Mug,
    Vase,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Part {
    pub shape: Shape,
    pub center: [i16; 3],
    pub size: [u16; 3],
    #[serde(default)]
    pub rotate: [i16; 3],
}
impl Part {
    pub fn valid(&self) -> bool {
        self.center.iter().all(|v| v.unsigned_abs() <= 5000)
            && self.size.iter().all(|s| (1..=3000).contains(s))
    }
}
#[derive(Default, Serialize)]
struct Mesh {
    vertices: Vec<[f64; 3]>,
    faces: Vec<Vec<usize>>,
}
impl Mesh {
    fn ring(&mut self, points: impl IntoIterator<Item = [f64; 3]>) -> Vec<usize> {
        let start = self.vertices.len();
        self.vertices.extend(points);
        (start..self.vertices.len()).collect()
    }
    fn join(&mut self, a: &[usize], b: &[usize]) {
        for i in 0..a.len() {
            let j = (i + 1) % a.len();
            self.faces.push(vec![a[i], a[j], b[j], b[i]]);
        }
    }
    fn lathe(&mut self, profile: &[(f64, f64)], segments: usize) {
        let mut last = Vec::new();
        for &(z, r) in profile {
            let ring = self.ring((0..segments).map(|i| {
                let angle = i as f64 * TAU / segments as f64;
                [r * angle.cos(), r * angle.sin(), z]
            }));
            if last.is_empty() {
                self.faces.push(ring.iter().copied().rev().collect());
            } else {
                self.join(&last, &ring)
            }
            last = ring
        }
        self.faces.push(last)
    }
    fn loop_tube(&mut self, handle: bool) {
        let mut last = Vec::new();
        let mut first = Vec::new();
        let n = if handle { 24 } else { 32 };
        for i in 0..n {
            let theta = if handle {
                (i as f64 / (n - 1) as f64 - 0.5) * 3.57
            } else {
                i as f64 * TAU / n as f64
            };
            let ring = self.ring((0..12).map(|k| {
                let alpha = k as f64 * TAU / 12.;
                if handle {
                    let r = 0.55 + 0.102 * alpha.cos();
                    [
                        0.96 + r * theta.cos(),
                        0.102 * alpha.sin(),
                        0.09 + r * theta.sin(),
                    ]
                } else {
                    let r = 0.76 + 0.24 * alpha.cos();
                    [r * theta.cos(), r * theta.sin(), alpha.sin()]
                }
            }));
            if i == 0 {
                first = ring.clone()
            } else {
                self.join(&ring, &last)
            }
            last = ring
        }
        if handle {
            self.faces.push(first);
            last.reverse();
            self.faces.push(last)
        } else {
            self.join(&first, &last)
        }
    }
    fn part(&mut self, p: &Part) {
        let first = self.vertices.len();
        match p.shape {
            Shape::Box => self.lathe(
                &[
                    (-1., std::f64::consts::SQRT_2),
                    (1., std::f64::consts::SQRT_2),
                ],
                4,
            ),
            Shape::Cylinder => self.lathe(&[(-1., 0.96), (-0.96, 1.), (0.96, 1.), (1., 0.96)], 32),
            Shape::Cone => self.lathe(&[(-1., 1.), (1., 0.015)], 32),
            Shape::Sphere => {
                let profile: Vec<_> = (-8..=8)
                    .map(|i| {
                        let t = i as f64 * TAU / 34.;
                        (t.sin(), t.cos())
                    })
                    .collect();
                self.lathe(&profile, 32)
            }
            Shape::Ring => self.loop_tube(false),
            Shape::Vase => self.lathe(
                &[
                    (-1., 0.53),
                    (-0.96, 0.65),
                    (-0.8, 0.82),
                    (-0.55, 0.96),
                    (-0.25, 1.),
                    (0.05, 0.96),
                    (0.29, 0.81),
                    (0.53, 0.56),
                    (0.73, 0.42),
                    (0.91, 0.43),
                    (0.98, 0.49),
                    (1., 0.46),
                    (0.98, 0.38),
                    (0.73, 0.33),
                    (0.51, 0.46),
                    (0.23, 0.74),
                    (-0.25, 0.90),
                    (-0.8, 0.68),
                ],
                40,
            ),
            Shape::Mug => {
                self.lathe(
                    &[
                        (-1., 0.82),
                        (-0.99, 0.87),
                        (-0.965, 0.91),
                        (-0.91, 0.93),
                        (0.9, 1.),
                        (0.968, 0.992),
                        (0.996, 0.968),
                        (1., 0.946),
                        (0.99, 0.919),
                        (0.964, 0.903),
                        (0.90, 0.9),
                        (-0.77, 0.83),
                        (-0.82, 0.80),
                        (-0.85, 0.74),
                    ],
                    48,
                );
                self.loop_tube(true);
            }
        }
        for v in &mut self.vertices[first..] {
            if p.shape == Shape::Box {
                turn(v, 0, 1, 45)
            }
            for (i, value) in v.iter_mut().enumerate() {
                *value *= f64::from(p.size[i]) / 200.;
            }
            turn(v, 1, 2, p.rotate[0]);
            turn(v, 2, 0, p.rotate[1]);
            turn(v, 0, 1, p.rotate[2]);
            for (i, value) in v.iter_mut().enumerate() {
                *value += f64::from(p.center[i]) / 100.;
            }
        }
    }
}
fn turn(v: &mut [f64; 3], x: usize, y: usize, degrees: i16) {
    let (s, c) = f64::from(degrees).to_radians().sin_cos();
    (v[x], v[y]) = (v[x] * c - v[y] * s, v[x] * s + v[y] * c);
}

async fn cli(args: &[&str]) -> Result<Value> {
    #[cfg(windows)]
    let exe = crate::cua::verified_exe(
        "dccmcp.exe",
        "805376d1bc1adb1650c7363dd0b382809810be15a0f16a36bbf3cc8094f13592",
    )?;
    #[cfg(target_os = "macos")]
    let exe = crate::cua::verified_exe(
        "dccmcp",
        option_env!("DCC_BUDDY_MCP_SHA256")
            .unwrap_or("65008bf5f2c94416c64fbf9d95dbff061edb3c3897e2f6b6013911959a66a1af"),
    )?;
    #[cfg(target_os = "linux")]
    let exe = crate::cua::verified_exe(
        "dccmcp",
        option_env!("DCC_BUDDY_MCP_SHA256")
            .context(tr!("computer.actions_blender_linux_digest_missing"))?,
    )?;
    let out = timeout(
        Duration::from_secs(25),
        crate::cua::child_process(exe)
            .args([
                "--no-auto-gateway",
                "--gateway",
                "local",
                "--no-update-maintenance",
                "--output",
                "json",
            ])
            .args(args)
            .env_remove("CUEMESH_TOKEN")
            .env_remove("DCC_MCP_BASE_URL")
            .env_remove("DCC_MCP_GATEWAY_PROFILE")
            .kill_on_drop(true)
            .stderr(Stdio::null())
            .output(),
    )
    .await??;
    ensure!(
        out.status.success(),
        "{}",
        tr!("computer.actions_blender_tool_unconfirmed")
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}
pub async fn instances() -> Result<Vec<Value>> {
    let list = cli(&["list"]).await?;
    Ok(list["instances"]
        .as_array()
        .context(tr!("computer.actions_blender_missing_instances"))?
        .iter()
        .filter(|i| {
            i["dcc_type"] == "blender"
                && i["host"] == "127.0.0.1"
                && i["status"] == "available"
                && i["pid"].is_u64()
                && i["instance_id"].is_string()
        })
        .cloned()
        .collect())
}
pub async fn resolve(t: &Target) -> Result<Value> {
    ensure!(
        t.app_name
            .trim_end_matches(".exe")
            .eq_ignore_ascii_case("blender"),
        "{}",
        tr!("computer.actions_blender_not_target")
    );
    let all = instances().await?;
    let mut found = all.iter().filter(|i| i["pid"] == t.pid);
    let entry = found
        .next()
        .context(tr!("computer.actions_blender_not_connected"))?;
    ensure!(
        found.next().is_none(),
        "{}",
        tr!("computer.actions_blender_multiple_instances")
    );
    Ok(json!({"instance":entry["instance_id"],"pid":t.pid,"scene":entry["scene"]}))
}
struct Temp(std::path::PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
async fn call(id: &str, tool: &str, body: Value, gate: Option<&Fence>) -> Result<Value> {
    use std::io::Write;
    let tmp = Temp(std::env::temp_dir().join(format!("dcc-buddy-{}.json", Uuid::new_v4())));
    let mut file = std::fs::File::create_new(&tmp.0)?;
    file.write_all(&serde_json::to_vec(&body)?)?;
    drop(file);
    if let Some(gate) = gate {
        gate.check()?;
    }
    let v = cli(&[
        "call",
        tool,
        "--instance-id",
        id,
        "--json-file",
        tmp.0
            .to_str()
            .context(tr!("computer.actions_blender_invalid_path"))?,
    ])
    .await?;
    ensure!(
        v["instance_id"] == id
            && v["backend_tool"] == tool
            && v["success"] == true
            && v["result"]["structuredContent"]["success"] == true,
        "{}",
        tr!("computer.actions_blender_create_failed")
    );
    Ok(v["result"]["structuredContent"]["context"].clone())
}

pub async fn create(name: &str, parts: &[Part], expected: &Value, gate: &Fence) -> Result<Value> {
    let id = expected["instance"]
        .as_str()
        .context(tr!("computer.actions_blender_invalid_instance"))?;
    let loaded = cli(&["load-skill", "blender-data-geometry", "--instance-id", id]).await?;
    ensure!(
        loaded["loaded"] == true,
        "{}",
        tr!("computer.actions_blender_data_geometry_required")
    );
    let mut mesh = Mesh::default();
    for part in parts {
        mesh.part(part)
    }
    ensure!(
        mesh.vertices.len() <= 30000 && mesh.faces.len() <= 50000,
        "{}",
        tr!("computer.actions_blender_mesh_budget")
    );
    let object = format!("{}-{}", name, &Uuid::new_v4().simple().to_string()[..6]);
    let mut body = serde_json::to_value(&mesh)?;
    body["name"] = json!(object);
    let start = Instant::now();
    let made = call(
        id,
        "blender_data_geometry__create_mesh_from_data",
        body,
        Some(gate),
    )
    .await?;
    let elapsed = start.elapsed();
    let check = Instant::now();
    let read = call(
        id,
        "blender_data_geometry__inspect_data_geometry",
        json!({"name":object}),
        None,
    )
    .await
    .context(tr!("computer.actions_blender_readback_failed"))?;
    ensure!(
        read["object_name"] == object
            && read["vertex_count"] == mesh.vertices.len()
            && read["face_count"] == mesh.faces.len()
            && ["topology_sha256", "position_float32_sha256"]
                .iter()
                .all(|key| read[*key].as_str().is_some_and(|s| s.len() == 64)
                    && made[*key] == read[*key]),
        "{}",
        tr!("computer.actions_blender_readback_mismatch")
    );
    Ok(
        json!({"verified":true,"mutated":true,"message":tr!("computer.actions_blender_verified", object = object, vertices = mesh.vertices.len(), faces = mesh.faces.len()),"dispatch":elapsed.as_millis(),"verify":check.elapsed().as_millis()}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn generated_surfaces_have_paired_edges() {
        for shape in [
            Shape::Mug,
            Shape::Ring,
            Shape::Box,
            Shape::Vase,
            Shape::Sphere,
            Shape::Cylinder,
            Shape::Cone,
        ] {
            let mut mesh = Mesh::default();
            mesh.part(&Part {
                shape,
                center: [0; 3],
                size: [100; 3],
                rotate: [0; 3],
            });
            let mut edges = std::collections::BTreeSet::new();
            for face in &mesh.faces {
                for i in 0..face.len() {
                    let pair = (face[i], face[(i + 1) % face.len()]);
                    assert!(pair.0 != pair.1 && pair.0 < mesh.vertices.len() && edges.insert(pair));
                }
            }
            assert!(edges.iter().all(|(a, b)| edges.contains(&(*b, *a))));
        }
    }
}

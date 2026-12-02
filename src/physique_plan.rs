//! Pure, bounded skeletal physique planning; never calls engine functions or writes game memory.
//! Torso/limb coefficients and bind-pose projection adapted from joeplenty/menyoo-dx12
//! d8a6f478473da4849c9297b91d7373d7d3db0509 (MIT; original repository LICENSE).
use std::collections::HashMap;

pub(crate) const MAX_SKELETON_BONES: usize = 1536;
pub(crate) const MAX_PLAN_BONES: usize = 1024;
pub(crate) type Bind = [[f32; 3]; 4];

const EXCLUDED: [&str; 7] = [
    "SKEL_Head", "SKEL_L_Hand", "SKEL_R_Hand", "SKEL_L_Foot", "SKEL_R_Foot",
    "PH_L_Hand", "PH_R_Hand",
];
const TORSO: [(&str, f32, f32, f32, f32, f32); 10] = [
    ("SKEL_Pelvis",     0.19, 0.04, 0.21, 0.04, 0.80),
    ("SKEL_Spine_Root", 0.24, 0.05, 0.26, 0.05, 0.74),
    ("SKEL_Spine0",     0.28, 0.06, 0.34, 0.07, 0.70),
    ("SKEL_Spine1",     0.30, 0.10, 0.37, 0.11, 0.68),
    ("SKEL_Spine2",     0.28, 0.18, 0.34, 0.18, 0.68),
    ("SKEL_Spine3",     0.24, 0.26, 0.26, 0.24, 0.70),
    ("SKEL_Spine4",     0.21, 0.24, 0.22, 0.22, 0.72),
    ("SKEL_Spine5",     0.18, 0.20, 0.19, 0.19, 0.75),
    ("SKEL_Spine6",     0.15, 0.16, 0.16, 0.16, 0.78),
    ("SKEL_Neck0",      0.11, 0.14, 0.12, 0.14, 0.82),
];
type LimbSpec = (&'static str, &'static str, f32, f32, f32, f32, bool);
const LIMBS: [LimbSpec; 10] = [
    ("SKEL_L_Clavicle", "SKEL_L_UpperArm", 0.16, 0.22, 0.72, 1.75, false),
    ("SKEL_R_Clavicle", "SKEL_R_UpperArm", 0.16, 0.22, 0.72, 1.75, false),
    ("SKEL_L_UpperArm", "SKEL_L_Forearm",  0.23, 0.32, 0.68, 1.78, false),
    ("SKEL_R_UpperArm", "SKEL_R_Forearm",  0.23, 0.32, 0.68, 1.78, false),
    ("SKEL_L_Forearm",  "SKEL_L_Hand",     0.17, 0.23, 0.72, 1.58, false),
    ("SKEL_R_Forearm",  "SKEL_R_Hand",     0.17, 0.23, 0.72, 1.58, false),
    ("SKEL_L_Thigh",    "SKEL_L_Calf",     0.05, 0.06, 0.78, 1.09, true),
    ("SKEL_R_Thigh",    "SKEL_R_Calf",     0.05, 0.06, 0.78, 1.09, true),
    ("SKEL_L_Calf",     "SKEL_L_Foot",     0.14, 0.16, 0.72, 1.32, false),
    ("SKEL_R_Calf",     "SKEL_R_Foot",     0.14, 0.16, 0.72, 1.32, false),
];

pub(crate) fn bone_names() -> Vec<&'static str> {
    let mut names = EXCLUDED.to_vec();
    names.extend(TORSO.iter().map(|s| s.0));
    for (name, child, ..) in LIMBS {
        names.push(name);
        names.push(child);
    }
    names.sort_unstable();
    names.dedup();
    names
}

pub(crate) fn bone_hash(name: &str) -> u32 {
    let mut h = 0u32;
    for b in name.bytes() {
        h = h.wrapping_add(u32::from(b.to_ascii_lowercase()));
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Entry {
    pub bone: usize,
    pub parent_entry: Option<usize>,
    pub scale: [f32; 3],
}

#[derive(Clone, Copy)]
enum Rule {
    Torso { width: f32, depth: f32 },
    Limb { radial: f32, direction: [f32; 3] },
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0]*b[0] + a[1]*b[1] + a[2]*b[2]
}

// Inverse-bind basis must be finite and reasonably orthonormal. Refuse
// unsupported matrices rather than project onto an invalid/zero axis.
fn valid_bind(b: Bind) -> bool {
    if !b.iter().flatten().all(|v| v.is_finite()) { return false; }
    for i in 0..3 {
        if !(0.8..=1.2).contains(&dot(b[i], b[i])) { return false; }
        for j in 0..i {
            if dot(b[i], b[j]).abs() > 0.15 { return false; }
        }
    }
    b[3].iter().all(|v| v.abs() < 1000.0)
}

fn bind_position(b: Bind) -> [f32; 3] {
    [-dot(b[0], b[3]), -dot(b[1], b[3]), -dot(b[2], b[3])]
}

fn project(rule: Rule, b: Bind) -> [f32; 3] {
    let mut out = [1.0; 3];
    match rule {
        Rule::Torso { width, depth } => {
            for i in 0..3 {
                let x = b[0][i].powi(2);
                let y = b[1][i].powi(2);
                let z = b[2][i].powi(2);
                out[i] = ((x*width + y*depth + z) / (x+y+z)).clamp(0.58, 2.15);
            }
        }
        Rule::Limb { radial, direction } => {
            let local = std::array::from_fn::<f32, 3, _>(|i|
                b[0][i]*direction[0] + b[1][i]*direction[1] + b[2][i]*direction[2]);
            let norm = dot(local, local);
            for i in 0..3 {
                let along = (local[i]*local[i]/norm).clamp(0.0, 1.0);
                out[i] = (radial + (1.0-radial)*along).clamp(0.58, 2.15);
            }
        }
    }
    out
}

fn topology(parents: &[i16]) -> Result<(Vec<usize>, Vec<Option<usize>>), &'static str> {
    let n = parents.len();
    let mut links = Vec::with_capacity(n);
    for (i, &p) in parents.iter().enumerate() {
        if p == -1 || p == i as i16 { links.push(None); }
        else if p >= 0 && (p as usize) < n { links.push(Some(p as usize)); }
        else { return Err("Invalid bone parent index."); }
    }
    let mut depth = vec![0usize; n];
    for i in 0..n {
        let mut cur = i;
        while let Some(p) = links[cur] {
            depth[i] += 1;
            if depth[i] >= n { return Err("Cyclic skeleton hierarchy."); }
            cur = p;
        }
    }
    let mut order: Vec<_> = (0..n).collect();
    order.sort_unstable_by_key(|&i| (depth[i], i));
    Ok((order, links))
}

/// Computes one immutable parent-before-child plan for a humanoid skeleton.
/// Distal subtrees stay at unit scale; they can translate rigidly with parents.
/// Reject incomplete or oversized plans rather than silently truncate.
pub(crate) fn build_plan(
    parents: &[i16], binds: &[Option<Bind>], names: &HashMap<&str, usize>,
    fat: f32, muscle: f32,
) -> Result<Vec<Entry>, &'static str> {
    let n = parents.len();
    if !(1..=MAX_SKELETON_BONES).contains(&n) || binds.len() != n {
        return Err("Invalid skeleton size.");
    }
    if !fat.is_finite() || !muscle.is_finite() { return Err("Invalid physique values."); }
    if names.values().any(|&i| i >= n) { return Err("Invalid named bone index."); }
    let (order, links) = topology(parents)?;
    let find = |name: &str| names.get(name).copied();
    // Reject non-humanoid and partially loaded skeletons. Prop anchors are optional.
    let mut mandatory = Vec::new();
    for name in EXCLUDED[..5].iter().copied().chain([
        "SKEL_Pelvis", "SKEL_Spine0", "SKEL_L_UpperArm", "SKEL_R_UpperArm",
        "SKEL_L_Forearm", "SKEL_R_Forearm", "SKEL_L_Thigh", "SKEL_R_Thigh",
        "SKEL_L_Calf", "SKEL_R_Calf",
    ]) {
        let i = find(name).ok_or("Required humanoid bone is missing.")?;
        if mandatory.contains(&i) { return Err("Required humanoid bones alias."); }
        mandatory.push(i);
    }
    let fat = fat.clamp(-1.5, 2.0);
    let muscle = muscle.clamp(-1.0, 2.0);
    if fat.abs() < 0.01 && muscle.abs() < 0.01 { return Ok(Vec::new()); }
    let mut excluded = vec![false; n];
    for name in EXCLUDED {
        if let Some(i) = find(name) { excluded[i] = true; }
    }
    for &i in &order {
        if let Some(p) = links[i] { excluded[i] = excluded[i] || excluded[p]; }
    }
    let mut rules = vec![None; n];
    let mut anchor = vec![false; n];
    for (name, fw, mw, fd, md, min) in TORSO {
        if let Some(i) = find(name).filter(|&i| !excluded[i]) {
            rules[i] = Some(Rule::Torso {
                width: (1.0 + fw*fat + mw*muscle).clamp(min, 1.85),
                depth: (1.0 + fd*fat + md*muscle).clamp(min, 1.85),
            });
            anchor[i] = true;
        }
    }
    if let Some(i) = find("SKEL_Head") { anchor[i] = true; }
    let get_bind = |i: usize| binds[i].filter(|b| valid_bind(*b)).ok_or("Invalid inverse-bind matrix.");
    for (name, child, fr, mr, min, max, lock) in LIMBS {
        if let Some(i) = find(name).filter(|&i| !excluded[i]) {
            let c = find(child).ok_or("Limb endpoint is missing.")?;
            let a = bind_position(get_bind(i)?);
            let b = bind_position(get_bind(c)?);
            let v = [b[0]-a[0], b[1]-a[1], b[2]-a[2]];
            let len = dot(v, v).sqrt();
            if !len.is_finite() || len <= 0.02 { return Err("Degenerate limb bind direction."); }
            rules[i] = Some(Rule::Limb {
                radial: (1.0 + fr*fat + mr*muscle).clamp(min, max),
                direction: [v[0]/len, v[1]/len, v[2]/len],
            });
            anchor[i] = lock;
        }
    }
    // Inherit only the original anatomical rule, with the same bounded
    // ancestor distance as upstream. Excluded subtrees cannot inherit.
    let original = rules.clone();
    for &i in &order {
        if excluded[i] || rules[i].is_some() { continue; }
        let mut cur = links[i];
        for _ in 0..12 {
            let Some(p) = cur else { break; };
            if excluded[p] { break; }
            if original[p].is_some() { rules[i] = original[p]; break; }
            cur = links[p];
        }
    }
    let mut entries: Vec<Entry> = Vec::new();
    let mut by_bone = vec![None; n];
    for i in order {
        let parent = links[i].and_then(|p| by_bone[p]);
        if rules[i].is_none() && parent.is_none() { continue; }
        if entries.len() >= MAX_PLAN_BONES { return Err("Sculptor bone plan exceeds capacity."); }
        let scale = if let Some(rule) = rules[i] { project(rule, get_bind(i)?) } else { [1.0; 3] };
        if !scale.iter().all(|v| v.is_finite() && (0.58..=2.15).contains(v)) {
            return Err("Invalid computed bone scale.");
        }
        by_bone[i] = Some(entries.len());
        entries.push(Entry { bone: i, parent_entry: if anchor[i] { None } else { parent }, scale });
    }
    if entries.is_empty() || !entries.iter().any(|e| e.scale != [1.0; 3]) {
        return Err("No usable body scaling rules.");
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn bind_at(x: f32, y: f32, z: f32) -> Option<Bind> {
        Some([[1.0,0.0,0.0],[0.0,1.0,0.0],[0.0,0.0,1.0],[-x,-y,-z]])
    }
    fn fixture() -> (Vec<i16>, Vec<Option<Bind>>, HashMap<&'static str, usize>) {
        let named = [
            ("SKEL_Pelvis", -1, [0.0,0.0,0.0]),
            ("SKEL_Spine0", 0, [0.0,0.0,1.0]),
            ("SKEL_Head", 1, [0.0,0.0,2.0]),
            ("SKEL_L_UpperArm", 1, [1.0,0.0,1.0]),
            ("SKEL_L_Forearm", 3, [2.0,0.0,1.0]),
            ("SKEL_L_Hand", 4, [3.0,0.0,1.0]),
            ("SKEL_R_UpperArm", 1, [-1.0,0.0,1.0]),
            ("SKEL_R_Forearm", 6, [-2.0,0.0,1.0]),
            ("SKEL_R_Hand", 7, [-3.0,0.0,1.0]),
            ("SKEL_L_Thigh", 0, [1.0,0.0,0.0]),
            ("SKEL_L_Calf", 9, [1.0,0.0,-1.0]),
            ("SKEL_L_Foot", 10, [1.0,0.0,-2.0]),
            ("SKEL_R_Thigh", 0, [-1.0,0.0,0.0]),
            ("SKEL_R_Calf", 12, [-1.0,0.0,-1.0]),
            ("SKEL_R_Foot", 13, [-1.0,0.0,-2.0]),
        ];
        let mut parents = Vec::new();
        let mut binds = Vec::new();
        let mut names = HashMap::new();
        for (i, (name, parent, p)) in named.into_iter().enumerate() {
            names.insert(name, i);
            parents.push(parent);
            binds.push(bind_at(p[0],p[1],p[2]));
        }
        // Unnamed clothing under spine; unnamed finger under hand.
        parents.extend([1, 5]);
        binds.extend([bind_at(0.1,0.1,1.0), bind_at(3.1,0.0,1.0)]);
        (parents, binds, names)
    }

    #[test]
    fn scaling_is_topological_and_preserves_distal_scale_and_limb_length() {
        let (p,b,n) = fixture();
        let plan = build_plan(&p,&b,&n,1.0,1.0).unwrap();
        for (i,e) in plan.iter().enumerate() {
            assert!(e.parent_entry.is_none_or(|parent| parent < i));
        }
        let scale = |i| plan.iter().find(|e| e.bone == i).unwrap().scale;
        assert_eq!(scale(2), [1.0; 3]);
        assert_eq!(scale(5), [1.0; 3]);
        assert_eq!(scale(16), [1.0; 3]);
        assert_eq!(scale(3)[0], 1.0);
        assert!(scale(3)[1] > 1.0);
        assert!(scale(15)[0] > 1.0);
        assert_eq!(plan.iter().find(|e| e.bone == 9).unwrap().parent_entry, None);
    }

    #[test]
    fn invalid_topology_missing_bones_and_nonfinite_data_fail_closed() {
        let (mut p,mut b,mut n) = fixture();
        p[0] = 1;
        assert!(build_plan(&p,&b,&n,1.0,1.0).is_err());
        p[0] = -1;
        assert!(build_plan(&p,&b,&n,f32::NAN,1.0).is_err());
        b[3] = None;
        assert!(build_plan(&p,&b,&n,1.0,1.0).is_err());
        b[3] = bind_at(1.0,0.0,1.0);
        n.remove("SKEL_Head");
        assert!(build_plan(&p,&b,&n,1.0,1.0).is_err());
    }

    #[test]
    fn neutral_plan_is_empty_and_hash_is_case_insensitive() {
        let (p,b,n) = fixture();
        assert!(build_plan(&p,&b,&n,0.0,0.0).unwrap().is_empty());
        assert_eq!(bone_hash("SKEL_Head"), bone_hash("skel_head"));
    }
}

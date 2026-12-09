#![allow(clippy::arithmetic_side_effects, clippy::needless_range_loop)]

use std::collections::HashMap;

use kaspa_consensus_core::{
    config::params::MAINNET_PARAMS,
    hashing::sighash::SigHashReusedValuesUnsync,
    mass::{ComputeBudget, MassCalculator, SCRIPT_UNITS_PER_COMPUTE_BUDGET_UNIT, ScriptUnits},
    subnets::SUBNETWORK_ID_NATIVE,
    tx::{
        ComputeCommit, MutableTransaction, Transaction, TransactionId, TransactionInput, TransactionOutpoint, TransactionOutput,
        UtxoEntry,
    },
};
use kaspa_txscript::{EngineCtx, TxScriptEngine, caches::Cache, opcodes::codes::*, pay_to_script_hash_script};
use kaspa_txscript_errors::TxScriptError;
use serde_json::Value;

const P: u32 = (1 << 31) - 1;
type Q = [u32; 4];
type Pt = [u32; 2];
const ZERO: Q = [0; 4];
const ONE: Q = [1, 0, 0, 0];

fn madd(a: u32, b: u32) -> u32 {
    let r = a + b;
    if r >= P { r - P } else { r }
}
fn msub(a: u32, b: u32) -> u32 {
    madd(a, (P - b) % P)
}
fn mmul(a: u32, b: u32) -> u32 {
    (a as u64 * b as u64 % P as u64) as u32
}
fn mpow(mut b: u32, mut e: u64) -> u32 {
    let mut r = 1;
    while e > 0 {
        if e & 1 == 1 {
            r = mmul(r, b);
        }
        b = mmul(b, b);
        e >>= 1;
    }
    r
}
fn minv(a: u32) -> u32 {
    assert_ne!(a, 0, "inverse of zero");
    mpow(a, P as u64 - 2)
}
fn cmul([a, b]: Pt, [c, d]: Pt) -> Pt {
    [msub(mmul(a, c), mmul(b, d)), madd(mmul(a, d), mmul(b, c))]
}
fn qadd(a: Q, b: Q) -> Q {
    std::array::from_fn(|i| madd(a[i], b[i]))
}
fn qsub(a: Q, b: Q) -> Q {
    std::array::from_fn(|i| msub(a[i], b[i]))
}
fn qmul([a0, a1, a2, a3]: Q, [b0, b1, b2, b3]: Q) -> Q {
    let ac = cmul([a0, a1], [b0, b1]);
    let [e, f] = cmul([a2, a3], [b2, b3]);
    let ad = cmul([a0, a1], [b2, b3]);
    let bc = cmul([a2, a3], [b0, b1]);
    [madd(ac[0], msub(madd(e, e), f)), madd(ac[1], madd(madd(f, f), e)), madd(ad[0], bc[0]), madd(ad[1], bc[1])]
}
fn qinv(a: Q) -> Q {
    assert_ne!(a, ZERO, "inverse of zero");
    let (mut r, mut b, mut e) = (ONE, a, (P as u128).pow(4) - 2);
    while e > 0 {
        if e & 1 == 1 {
            r = qmul(r, b);
        }
        b = qmul(b, b);
        e >>= 1;
    }
    r
}
fn m(x: u32) -> Q {
    [x, 0, 0, 0]
}
fn im(a: Q) -> Q {
    [0, 0, a[2], a[3]]
}
fn conj([x, y]: Pt) -> Pt {
    [x, msub(0, y)]
}
fn double_x(x: u32) -> u32 {
    msub(madd(mmul(x, x), mmul(x, x)), 1)
}
fn gen_pt(log: u32) -> Pt {
    let mut g = [2, 1268011823];
    for _ in log..31 {
        g = cmul(g, g);
    }
    g
}
fn e4(x: u32) -> Vec<u8> {
    x.to_le_bytes().to_vec()
}
fn eq_(q: Q) -> Vec<u8> {
    q.iter().flat_map(|l| l.to_le_bytes()).collect()
}
fn ept(p: Pt) -> Vec<u8> {
    p.iter().flat_map(|l| l.to_le_bytes()).collect()
}

fn arr(v: &Value) -> &Vec<Value> {
    v.as_array().expect("array")
}
fn u(v: &Value) -> u32 {
    v.as_u64().expect("u32") as u32
}
fn us(v: &Value) -> Vec<u32> {
    arr(v).iter().map(u).collect()
}
fn qv(v: &Value) -> Q {
    us(v).try_into().expect("QM31")
}
fn hv(v: &Value) -> Vec<u8> {
    us(v).iter().flat_map(|w| w.to_le_bytes()).collect()
}

struct Proof {
    j: Value,
}
impl Proof {
    fn c(&self, k: &str) -> u32 {
        u(&self.j["config"][k])
    }
    fn p(&self, k: &str) -> &Value {
        &self.j["proof"][k]
    }
    fn dbg(&self, k: &str) -> &Value {
        &self.j["debug"][k]
    }
    fn n_cols(&self) -> [usize; 4] {
        us(&self.j["config"]["n_columns"]).iter().map(|&x| x as usize).collect::<Vec<_>>().try_into().unwrap()
    }
    fn fri_steps(&self) -> Vec<u32> {
        let (mut left, step) = (self.c("log_trace_size"), self.c("fold_step"));
        let mut steps = vec![];
        while left > 0 {
            steps.push(step.min(left));
            left -= step.min(left);
        }
        steps
    }
    fn leaf_order(&self, t: usize) -> Vec<usize> {
        let n = self.n_cols()[t];
        if t == 0 || t == 3 {
            return (0..n).collect();
        }
        let key = if t == 1 { "component_trace_columns" } else { "component_interaction_columns" };
        let sizes: Vec<u32> = us(&self.j["config"]["component_log_sizes"])
            .into_iter()
            .zip(us(&self.j["config"][key]))
            .flat_map(|(log, n)| std::iter::repeat_n(log, n as usize))
            .collect();
        assert_eq!(sizes.len(), n);
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by_key(|&c| (sizes[c], c));
        order
    }
    fn sample(&self, t: usize, col: usize, query: usize) -> u32 {
        u(&self.p("samples")[t][col][query])
    }
}

struct Response {
    group: usize,
    oods_value: Q,
    oods_offset: usize,
    trace: usize,
    col: usize,
}

struct Group {
    offset: Option<Pt>,
    a: Q,
    b: Q,
    d: Q,
    e: Q,
    f: Q,
}

#[derive(Clone, PartialEq, Debug)]
struct Slot {
    name: Option<String>,
    width: usize,
}

const FAIL_BASE: i64 = 1_000_000_000;

struct G {
    s: Vec<u8>,
    st: Vec<Slot>,
    debug: bool,
    checks: Vec<String>,
    sections: Vec<(&'static str, usize)>,
}

impl G {
    fn new(debug: bool, inputs: &[(&str, usize)]) -> Self {
        let st = inputs.iter().map(|(n, w)| Slot { name: Some(n.to_string()), width: *w }).collect();
        Self { s: vec![], st, debug, checks: vec![], sections: vec![] }
    }
    fn section(&mut self, name: &'static str) {
        self.sections.push((name, self.s.len()));
    }
    fn raw_num(s: &mut Vec<u8>, n: i64) {
        match n {
            0 => s.push(OpFalse),
            1..=16 => s.push(0x50 + n as u8),
            _ => {
                let mut b: Vec<u8> = n.to_le_bytes().into_iter().rev().skip_while(|&x| x == 0).collect();
                b.reverse();
                if b.last().unwrap() & 0x80 != 0 {
                    b.push(0);
                }
                Self::raw_data(s, &b);
            }
        }
    }
    fn raw_data(s: &mut Vec<u8>, d: &[u8]) {
        match d.len() {
            n @ 1..=75 => s.push(n as u8),
            n @ 76..=255 => s.extend([OpPushData1, n as u8]),
            n @ 256..=65535 => {
                s.push(OpPushData2);
                s.extend((n as u16).to_le_bytes())
            }
            n => {
                s.push(OpPushData4);
                s.extend((n as u32).to_le_bytes())
            }
        }
        s.extend_from_slice(d);
    }
    fn push(&mut self, width: usize) {
        self.st.push(Slot { name: None, width });
    }
    fn data(&mut self, d: &[u8]) {
        Self::raw_data(&mut self.s, d);
        self.push(d.len());
    }
    fn num(&mut self, n: i64) {
        Self::raw_num(&mut self.s, n);
        self.push(0);
    }
    fn op(&mut self, code: u8, pops: usize, push: Option<usize>) {
        self.s.push(code);
        assert!(self.st.len() >= pops, "stack underflow at {code:#x}");
        self.st.truncate(self.st.len() - pops);
        if let Some(w) = push {
            self.push(w);
        }
    }
    fn top(&self) -> &Slot {
        self.st.last().unwrap()
    }
    fn name(&mut self, n: &str) {
        assert!(self.st.iter().all(|s| s.name.as_deref() != Some(n)), "duplicate slot {n}");
        self.st.last_mut().unwrap().name = Some(n.to_string());
    }
    fn depth(&self, n: &str) -> usize {
        self.st.iter().rev().position(|s| s.name.as_deref() == Some(n)).unwrap_or_else(|| panic!("no slot {n}"))
    }
    fn pick(&mut self, n: &str) {
        let (d, w) = (self.depth(n), self.st[self.st.len() - 1 - self.depth(n)].width);
        if d == 0 {
            self.op(OpDup, 0, Some(w));
        } else {
            self.num(d as i64);
            self.op(OpPick, 1, Some(w));
        }
    }
    fn take(&mut self, n: &str) {
        let d = self.depth(n);
        let idx = self.st.len() - 1 - d;
        let slot = self.st.remove(idx);
        match d {
            0 => {}
            1 => self.s.push(OpSwap),
            2 => self.s.push(OpRot),
            _ => {
                Self::raw_num(&mut self.s, d as i64);
                self.s.push(OpRoll);
            }
        }
        self.st.push(Slot { name: None, width: slot.width });
    }
    fn drop_slot(&mut self, n: &str) {
        self.take(n);
        self.op(OpDrop, 1, None);
    }
    fn roll(&mut self, depth: usize) {
        Self::raw_num(&mut self.s, depth as i64);
        self.s.push(OpRoll);
        let slot = self.st.remove(self.st.len() - 1 - depth);
        self.st.push(slot);
    }
    fn swap(&mut self) {
        self.s.push(OpSwap);
        let n = self.st.len();
        self.st.swap(n - 1, n - 2);
    }
    fn f(&mut self, code: u8) {
        let n = self.st.len();
        let w = self.st[n - 1].width.max(self.st[n - 2].width);
        self.op(code, 2, Some(w));
    }
    fn inv(&mut self) {
        let w = self.top().width;
        self.op(OpQm31Inv, 1, Some(w));
    }
    fn cat(&mut self) {
        let n = self.st.len();
        let w = self.st[n - 1].width + self.st[n - 2].width;
        self.op(OpCat, 2, Some(w));
    }
    fn blake(&mut self) {
        self.op(OpBlake2s, 1, Some(32));
    }
    fn substr(&mut self, from: usize, to: usize) {
        self.num(from as i64);
        self.num(to as i64);
        self.op(OpSubstr, 3, Some(to - from));
    }
    fn read(&mut self, at: usize, len: usize) {
        self.num(at as i64);
        self.num((at + len) as i64);
        self.op(OpTxPayloadSubstr, 2, Some(len));
    }
    fn read_at(&mut self, base: &str, off: usize, len: usize) {
        self.pick(base);
        if off > 0 {
            self.num(off as i64);
            self.op(OpAdd, 2, Some(0));
        }
        self.read_dyn(len);
    }
    fn read_dyn(&mut self, len: usize) {
        self.op(OpDup, 0, Some(0));
        self.num(len as i64);
        self.op(OpAdd, 2, Some(0));
        self.op(OpTxPayloadSubstr, 2, Some(len));
    }
    fn widen(&mut self) {
        if self.top().width != 16 {
            self.data(&eq_(ZERO));
            self.f(OpQm31Add);
        }
    }
    fn fail_branch(&mut self, label: String) {
        let id = self.checks.len() as i64;
        self.checks.push(label);
        Self::raw_num(&mut self.s, FAIL_BASE + 2 * id);
        Self::raw_num(&mut self.s, FAIL_BASE + 2 * id + 1);
        self.s.push(OpTxPayloadSubstr);
    }
    fn check(&mut self, label: &str) {
        if self.debug {
            self.op(OpEqual, 2, Some(0));
            self.op(OpNotIf, 1, None);
            self.fail_branch(label.to_string());
            self.s.push(OpEndIf);
        } else {
            self.op(OpEqualVerify, 2, None);
        }
    }
    fn check_num(&mut self, label: &str) {
        if self.debug {
            self.op(OpNumEqual, 2, Some(0));
            self.op(OpNotIf, 1, None);
            self.fail_branch(label.to_string());
            self.s.push(OpEndIf);
        } else {
            self.op(OpNumEqualVerify, 2, None);
        }
    }
    fn expect(&mut self, n: &str, bytes: &[u8]) {
        if self.debug {
            self.pick(n);
            self.data(bytes);
            self.check(&format!("expect {n}"));
        }
    }
    fn repeat(&mut self, count: usize, body: impl FnOnce(&mut G)) {
        self.num(count as i64);
        self.op(OpRepeat, 1, None);
        let before = self.st.clone();
        body(self);
        assert_eq!(self.st, before, "loop body must be stack-neutral");
        self.s.push(OpEndRepeat);
    }
    fn index(&mut self) {
        self.s.push(OpRepeatIndex);
        self.push(0);
    }
    fn iff(&mut self, body: impl FnOnce(&mut G)) {
        self.op(OpIf, 1, None);
        let before = self.st.clone();
        body(self);
        assert_eq!(self.st, before, "branch must be stack-neutral");
        self.s.push(OpEndIf);
    }
    fn bit(&mut self, n: &str, i: u32) {
        self.pick(n);
        if i > 0 {
            self.num(1i64 << i);
            self.op(OpDiv, 2, Some(0));
        }
        self.num(2);
        self.op(OpMod, 2, Some(0));
    }
}

#[derive(Default)]
struct Payload {
    b: Vec<u8>,
}
impl Payload {
    fn put(&mut self, bytes: &[u8]) -> usize {
        self.b.extend_from_slice(bytes);
        self.b.len() - bytes.len()
    }
}

const GATE_RELATION_ID: u32 = 378353459;
const OUTPUT_START: u32 = 3;
const U_VAR_IDX: u32 = 2;
const POW_PREFIX: u32 = 0x12345678;

#[derive(Default, Clone, PartialEq, Debug)]
struct QueryLayout {
    leaf: [usize; 4],
    path: [usize; 4],
    fri_witness: Vec<usize>,
    fri_path: Vec<usize>,
}

struct Built {
    redeem: Vec<u8>,
    sig_prefix: Vec<u8>,
    payload: Vec<u8>,
    checks: Vec<String>,
    sections: Vec<(&'static str, usize)>,
    at: HashMap<&'static str, usize>,
}

fn build(pf: &Proof, debug: bool) -> Built {
    let n_queries = pf.c("n_queries") as usize;
    let log_n = pf.c("log_eval_size");
    let log_blowup = pf.c("log_blowup");
    let n_cols = pf.n_cols();
    let steps = pf.fri_steps();
    let cumulative: Vec<bool> = arr(&pf.j["config"]["cumulative"]).iter().map(|b| b.as_bool().unwrap()).collect();

    let z = qv(pf.dbg("z"));
    let alpha = qv(pf.dbg("alpha"));
    let oods_x = qv(pf.dbg("oods_x"));
    let oods_y = qv(pf.dbg("oods_y"));
    let oqc = qv(pf.dbg("oods_quotient_coef"));
    let fri_alphas: Vec<Q> = arr(pf.dbg("fri_alphas")).iter().map(qv).collect();
    let query_bits: Vec<Vec<u32>> = arr(pf.dbg("query_bits")).iter().map(us).collect();
    let queries: Vec<usize> = (0..n_queries).map(|k| (0..log_n as usize).map(|b| (query_bits[b][k] as usize) << b).sum()).collect();

    let mut pl = Payload::default();

    let salt = pl.put(&eq_(qv(pf.p("channel_salt"))));
    let trace_root = pl.put(&hv(pf.p("trace_root")));
    let interaction_root = pl.put(&hv(pf.p("interaction_root")));
    let composition_root = pl.put(&hv(pf.p("composition_root")));
    let nonce = |k: &str| us(pf.p(k)).iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
    let interaction_nonce = pl.put(&nonce("interaction_pow_nonce"));
    let oods_nonce = pl.put(&nonce("oods_pow_nonce"));
    let claimed: Vec<Q> = arr(pf.p("claimed_sums")).iter().map(qv).collect();
    let claimed_off = pl.put(&claimed.iter().flat_map(|q| eq_(*q)).collect::<Vec<_>>());

    let oods_block = pl.b.len();
    let mut oods_offset: HashMap<(&str, usize), usize> = HashMap::new();
    for (key, name) in [("pre_at_oods", "pre"), ("trace_at_oods", "trace")] {
        for (k, v) in arr(pf.p(key)).iter().enumerate() {
            oods_offset.insert((name, k), pl.put(&eq_(qv(v))));
        }
    }
    for k in 0..n_cols[2] {
        if !pf.p("int_at_prev")[k].is_null() {
            oods_offset.insert(("intp", k), pl.put(&eq_(qv(&pf.p("int_at_prev")[k]))));
        }
        oods_offset.insert(("int", k), pl.put(&eq_(qv(&pf.p("int_at_oods")[k]))));
    }
    for (k, v) in arr(pf.p("comp_at_oods")).iter().enumerate() {
        oods_offset.insert(("comp", k), pl.put(&eq_(qv(v))));
    }
    let oods_len = pl.b.len() - oods_block;
    let oods_val = |name: &str, k: usize, pl: &Payload| -> Q {
        let o = oods_offset[&(name, k)];
        std::array::from_fn(|i| u32::from_le_bytes(pl.b[o + 4 * i..o + 4 * i + 4].try_into().unwrap()))
    };

    let output = hv(&pf.j["statement"]["output_digest"]);
    let alpha2 = qmul(alpha, alpha);
    let alpha3 = qmul(alpha2, alpha);
    let alpha4 = qmul(alpha3, alpha);
    let mut logup_terms = vec![];
    for i in 0..8 {
        let lo = u16::from_le_bytes(output[4 * i..4 * i + 2].try_into().unwrap()) as u32;
        let hi = u16::from_le_bytes(output[4 * i + 2..4 * i + 4].try_into().unwrap()) as u32;
        let c = qsub(
            qadd(qadd(qadd(m(GATE_RELATION_ID), qmul(m(OUTPUT_START + i as u32), alpha)), qmul(m(lo), alpha2)), qmul(m(hi), alpha3)),
            z,
        );
        logup_terms.push(qinv(c));
    }
    logup_terms.push(qinv(qsub(qadd(qadd(m(GATE_RELATION_ID), qmul(m(U_VAR_IDX), alpha)), alpha4), z)));
    let logup_total = claimed.iter().chain(&logup_terms).fold(ZERO, |acc, x| qadd(acc, *x));
    assert_eq!(logup_total, ZERO, "native LogUp sum");

    let ir = arr(&pf.j["composition_ir"]).clone();

    let exported: &Vec<Value> = arr(pf.dbg("oods_responses"));
    let mut group_keys: Vec<(u64, u64)> = vec![];
    let mut group_pts: Vec<(Q, Q)> = vec![];
    let mut responses: Vec<Response> = vec![];
    {
        let mut spec: Vec<(usize, usize, &str)> = vec![];
        spec.extend((0..n_cols[0]).map(|c| (0, c, "pre")));
        spec.extend((0..n_cols[1]).map(|c| (1, c, "trace")));
        for c in 0..n_cols[2] {
            if cumulative[c] {
                spec.extend([(2, c, "int"), (2, c, "intp"), (2, c, "int")]);
            } else {
                spec.push((2, c, "int"));
            }
        }
        spec.extend((0..n_cols[3]).map(|c| (3, c, "comp")));
        assert_eq!(spec.len(), exported.len(), "OODS response count");
        for ((t, c, name), e) in spec.into_iter().zip(exported) {
            assert_eq!((u(&e["trace"]) as usize, u(&e["col"]) as usize), (t, c));
            let key = (e["pt"][0].as_u64().unwrap(), e["pt"][1].as_u64().unwrap());
            let group = group_keys.iter().position(|k| *k == key).unwrap_or_else(|| {
                group_keys.push(key);
                group_pts.push((qv(&e["ptv"][0]), qv(&e["ptv"][1])));
                group_keys.len() - 1
            });
            responses.push(Response {
                group,
                oods_value: oods_val(name, c, &pl),
                oods_offset: oods_offset[&(name, c)],
                trace: t,
                col: c,
            });
        }
    }
    let mut groups: Vec<Group> = group_pts
        .iter()
        .map(|&(gx, gy)| {
            let offset = if (gx, gy) == (oods_x, oods_y) {
                None
            } else {
                let ox = qadd(qmul(gx, oods_x), qmul(gy, oods_y));
                let oy = qsub(qmul(gy, oods_x), qmul(gx, oods_y));
                assert!(ox[1..] == [0; 3] && oy[1..] == [0; 3], "sample point offset must be an M31 point");
                Some([ox[0], oy[0]])
            };
            let (d, e) = (im(gy), im(gx));
            Group { offset, a: ZERO, b: ZERO, d, e, f: qsub(qmul(d, gx), qmul(e, gy)) }
        })
        .collect();
    let mut mul_v = vec![ZERO; groups.len()];
    let mut p = [0, 0, P - 2, 0];
    for (i, r) in responses.iter().enumerate() {
        if i > 0 {
            p = qmul(p, oqc);
        }
        groups[r.group].a = qadd(groups[r.group].a, qmul(p, im(r.oods_value)));
        mul_v[r.group] = qadd(mul_v[r.group], qmul(p, r.oods_value));
    }
    for (gi, g) in groups.iter_mut().enumerate() {
        g.b = qsub(qmul(g.d, mul_v[gi]), qmul(g.a, group_pts[gi].1));
    }
    assert_ne!(groups.iter().fold(ONE, |acc, g| qmul(acc, g.d)), ZERO);

    let fri_roots: Vec<usize> = arr(pf.p("fri_roots")).iter().map(|r| pl.put(&hv(r))).collect();
    let last_layer = qv(&pf.p("fri_last_layer")[0]);
    let last_layer_off = pl.put(&eq_(last_layer));
    let fri_nonce = pl.put(&nonce("fri_pow_nonce"));

    let q_base = pl.b.len();
    let mut layout: Option<QueryLayout> = None;
    let mut stride = 0;
    let fri_input_expected: Vec<Q> = arr(pf.dbg("fri_input")).iter().map(qv).collect();
    for k in 0..n_queries {
        let start = pl.b.len();
        let rel = |o: usize| o - start;
        let mut ql = QueryLayout::default();
        let q = queries[k];
        let qx = u(&pf.dbg("query_x")[k]);
        let qy = u(&pf.dbg("query_y")[k]);
        for t in 0..4 {
            let leaf: Vec<u8> = pf.leaf_order(t).iter().flat_map(|&c| e4(pf.sample(t, c, k))).collect();
            ql.leaf[t] = rel(pl.put(&leaf));
            let path: Vec<u8> = arr(&pf.p("auth_paths")[t][k]).iter().flat_map(hv).collect();
            ql.path[t] = rel(pl.put(&path));
        }

        let mut s_acc = vec![ZERO; groups.len()];
        let mut p = [0, 0, P - 2, 0];
        for (i, r) in responses.iter().enumerate() {
            if i > 0 {
                p = qmul(p, oqc);
            }
            s_acc[r.group] = qadd(s_acc[r.group], qmul(p, m(pf.sample(r.trace, r.col, k))));
        }
        let mut fri_input = ZERO;
        for (g, s) in groups.iter().zip(&s_acc) {
            let num = qsub(qadd(qmul(g.a, m(qy)), g.b), qmul(g.d, *s));
            let den = qsub(qmul(g.d, m(qx)), qadd(qmul(g.e, m(qy)), g.f));
            fri_input = qadd(fri_input, qmul(num, qinv(den)));
        }
        assert_eq!(fri_input, fri_input_expected[k], "native DEEP quotient, query {k}");

        let mut cur = fri_input;
        let mut shift = 0u32;
        let mut base: Pt = [qx, qy];
        let mut n_doubles = 0;
        for (l, &step) in steps.iter().enumerate() {
            let bits_l: Vec<u32> = (0..step).map(|i| ((q >> (shift + i)) & 1) as u32).collect();
            if l == 0 {
                if bits_l[0] == 1 {
                    base = conj(base);
                }
                for (i, &b) in bits_l.iter().enumerate().skip(1) {
                    if b == 1 {
                        base = cmul(base, conj(gen_pt(i as u32)));
                    }
                }
            } else {
                for _ in 0..n_doubles {
                    base = cmul(base, base);
                }
                for (i, &b) in bits_l.iter().enumerate() {
                    if b == 1 {
                        base = cmul(base, conj(gen_pt(i as u32 + 1)));
                    }
                }
            }
            let twiddles = fri_twiddles(base, step, l == 0);
            n_doubles = if l == 0 { step - 1 } else { step };

            let witness: Vec<Q> = arr(&pf.p("fri_witness")[l][k]).iter().map(qv).collect();
            let pos = (q >> shift) & ((1 << step) - 1);
            assert_eq!(witness[pos], cur, "native FRI coset check, query {k} layer {l}");
            ql.fri_witness.push(rel(pl.put(&witness.iter().flat_map(|q| eq_(*q)).collect::<Vec<_>>())));
            ql.fri_path.push(rel(pl.put(&arr(&pf.p("fri_auth_paths")[l][k]).iter().flat_map(hv).collect::<Vec<_>>())));

            let mut values = witness;
            let mut a = fri_alphas[l];
            for tws in &twiddles {
                values = (0..tws.len())
                    .map(|j| {
                        let (even, odd) = (values[2 * j], values[2 * j + 1]);
                        qadd(qadd(even, odd), qmul(a, qmul(qsub(even, odd), m(tws[j]))))
                    })
                    .collect();
                a = qmul(a, a);
            }
            cur = values[0];
            shift += step;
        }
        assert_eq!(cur, last_layer, "native FRI last layer, query {k}");

        let size = pl.b.len() - start;
        match &layout {
            None => {
                layout = Some(ql);
                stride = size;
            }
            Some(first) => assert!(*first == ql && stride == size, "query blocks must share one layout"),
        }
    }
    let ql = layout.unwrap();

    let config12: Vec<u8> =
        std::iter::once(log_blowup as u8).chain(us(&pf.j["config"]["component_log_sizes"]).iter().map(|&x| x as u8)).collect();
    assert_eq!(config12.len(), 12);
    let root_bytes = hv(&pf.j["statement"]["preprocessed_root"]);

    let mut g = G::new(debug, &[("root", 32), ("output", 32)]);
    let mut n_draws = 0u32;

    g.data(&[0; 32]);
    g.name("D");
    let mix = |g: &mut G, n_draws: &mut u32| {
        g.take("D");
        g.swap();
        g.cat();
        g.blake();
        g.name("D");
        *n_draws = 0;
    };
    let draw_u32s = |g: &mut G, n_draws: &mut u32| {
        g.pick("D");
        let mut d = n_draws.to_le_bytes().to_vec();
        d.push(0);
        g.data(&d);
        g.cat();
        g.blake();
        *n_draws += 1;
    };
    let draw_qm31 = |g: &mut G, n_draws: &mut u32| {
        draw_u32s(g, n_draws);
        g.name("H");
        for i in 0..4 {
            for (word, double) in [(2 * i, false), (2 * i + 1, true)] {
                g.pick("H");
                g.substr(4 * word, 4 * word + 4);
                g.data(&[0]);
                g.cat();
                if double {
                    g.op(OpDup, 0, Some(0));
                    g.op(OpAdd, 2, Some(0));
                    g.op(OpAdd, 2, Some(0));
                }
            }
            g.num(P as i64);
            g.op(OpMod, 2, Some(0));
            g.num(4);
            g.op(OpNum2Bin, 2, Some(4));
            if i > 0 {
                g.cat();
            }
        }
        g.drop_slot("H");
    };
    let pow = |g: &mut G, n_draws: &mut u32, bits: u32, nonce_off: usize| {
        g.data(&POW_PREFIX.to_le_bytes());
        g.pick("D");
        g.cat();
        g.data(&bits.to_le_bytes());
        g.cat();
        g.blake();
        g.read(nonce_off, 8);
        g.cat();
        g.blake();
        g.substr(0, 4);
        g.data(&[0]);
        g.cat();
        g.num(1i64 << bits);
        g.op(OpMod, 2, Some(0));
        g.num(0);
        g.check_num("proof of work");
        g.read(nonce_off, 8);
        mix(g, n_draws);
    };

    g.read(salt, 16);
    mix(&mut g, &mut n_draws);
    let fri_words: Vec<u8> =
        [pf.c("pow_bits"), log_blowup, n_queries as u32, 0, pf.c("fold_step")].iter().flat_map(|w| w.to_le_bytes()).collect();
    g.data(&fri_words);
    mix(&mut g, &mut n_draws);
    g.pick("root");
    mix(&mut g, &mut n_draws);
    g.data(&config12);
    g.pick("root");
    g.cat();
    g.blake();
    if debug {
        g.op(OpDup, 0, Some(32));
        g.data(&hv(&pf.j["statement"]["circuit_hash"]));
        g.check("circuit hash");
    }
    mix(&mut g, &mut n_draws);
    g.pick("output");
    mix(&mut g, &mut n_draws);
    g.read(trace_root, 32);
    mix(&mut g, &mut n_draws);
    pow(&mut g, &mut n_draws, pf.c("interaction_pow_bits"), interaction_nonce);
    draw_qm31(&mut g, &mut n_draws);
    g.name("z");
    draw_qm31(&mut g, &mut n_draws);
    g.name("alpha");
    g.expect("z", &eq_(z));
    g.expect("alpha", &eq_(alpha));

    g.pick("alpha");
    g.pick("alpha");
    g.f(OpQm31Mul);
    g.name("a2");
    g.pick("a2");
    g.pick("alpha");
    g.f(OpQm31Mul);
    g.name("a3");
    g.data(&eq_(ZERO));
    g.name("sum");
    for i in 0..9usize {
        g.data(&e4(GATE_RELATION_ID));
        g.pick("alpha");
        g.data(&e4(if i < 8 { OUTPUT_START + i as u32 } else { U_VAR_IDX }));
        g.f(OpQm31Mul);
        g.f(OpQm31Add);
        if i < 8 {
            for (half, power) in [(0, "a2"), (2, "a3")] {
                g.pick("output");
                g.substr(4 * i + half, 4 * i + half + 2);
                g.data(&[0, 0]);
                g.cat();
                g.pick(power);
                g.f(OpQm31Mul);
                g.f(OpQm31Add);
            }
        } else {
            g.pick("a3");
            g.pick("alpha");
            g.f(OpQm31Mul);
            g.f(OpQm31Add);
        }
        g.pick("z");
        g.f(OpQm31Sub);
        g.inv();
        g.take("sum");
        g.f(OpQm31Add);
        g.name("sum");
    }
    for c in 0..claimed.len() {
        g.take("sum");
        g.read(claimed_off + 16 * c, 16);
        g.f(OpQm31Add);
        g.name("sum");
    }
    g.take("sum");
    g.data(&eq_(ZERO));
    g.check("logup sum");
    g.drop_slot("a2");
    g.drop_slot("a3");

    g.read(claimed_off, 16 * claimed.len());
    mix(&mut g, &mut n_draws);
    g.read(interaction_root, 32);
    mix(&mut g, &mut n_draws);
    draw_qm31(&mut g, &mut n_draws);
    g.name("coeff");
    g.read(composition_root, 32);
    mix(&mut g, &mut n_draws);
    pow(&mut g, &mut n_draws, pf.c("oods_pow_bits"), oods_nonce);

    draw_qm31(&mut g, &mut n_draws);
    g.name("t");
    g.pick("t");
    g.pick("t");
    g.f(OpQm31Mul);
    g.name("t2");
    g.pick("t2");
    g.data(&eq_(ONE));
    g.f(OpQm31Add);
    g.inv();
    g.name("den_inv");
    g.data(&eq_(ONE));
    g.take("t2");
    g.f(OpQm31Sub);
    g.pick("den_inv");
    g.f(OpQm31Mul);
    g.name("px");
    g.pick("t");
    g.take("t");
    g.f(OpQm31Add);
    g.take("den_inv");
    g.f(OpQm31Mul);
    g.name("py");
    g.expect("px", &eq_(oods_x));
    g.expect("py", &eq_(oods_y));
    g.read(oods_block, oods_len);
    mix(&mut g, &mut n_draws);

    g.section("transcript, proof-of-work, LogUp, OODS point");
    emit_ir(&mut g, &ir, &oods_offset, claimed_off);

    g.section("composition check (translated circuit gates)");
    draw_qm31(&mut g, &mut n_draws);
    g.name("oqc");
    g.expect("oqc", &eq_(oqc));
    for (l, &root) in fri_roots.iter().enumerate() {
        g.read(root, 32);
        mix(&mut g, &mut n_draws);
        draw_qm31(&mut g, &mut n_draws);
        g.name(&format!("fa{l}_0"));
        g.expect(&format!("fa{l}_0"), &eq_(fri_alphas[l]));
        for f in 1..steps[l] {
            g.pick(&format!("fa{l}_{}", f - 1));
            g.op(OpDup, 0, Some(16));
            g.f(OpQm31Mul);
            g.name(&format!("fa{l}_{f}"));
        }
    }
    g.read(last_layer_off, 16);
    mix(&mut g, &mut n_draws);
    pow(&mut g, &mut n_draws, pf.c("pow_bits"), fri_nonce);
    for i in 0..n_queries.div_ceil(8) {
        draw_u32s(&mut g, &mut n_draws);
        if i > 0 {
            g.cat();
        }
    }
    g.name("QW");
    g.drop_slot("D");

    g.section("FRI commitments, query draws");
    for (gi, grp) in groups.iter().enumerate() {
        match grp.offset {
            None => {
                g.pick("px");
                g.name(&format!("gx{gi}"));
                g.pick("py");
                g.name(&format!("gy{gi}"));
            }
            Some([cx, cy]) => {
                g.pick("px");
                g.data(&e4(cx));
                g.f(OpQm31Mul);
                g.pick("py");
                g.data(&e4(cy));
                g.f(OpQm31Mul);
                g.f(OpQm31Sub);
                g.name(&format!("gx{gi}"));
                g.pick("px");
                g.data(&e4(cy));
                g.f(OpQm31Mul);
                g.pick("py");
                g.data(&e4(cx));
                g.f(OpQm31Mul);
                g.f(OpQm31Add);
                g.name(&format!("gy{gi}"));
            }
        }
        for (src, dst) in [("gy", "d"), ("gx", "e")] {
            g.data(&[0; 8]);
            g.pick(&format!("{src}{gi}"));
            g.substr(8, 16);
            g.cat();
            g.name(&format!("{dst}{gi}"));
        }
        g.pick(&format!("d{gi}"));
        g.pick(&format!("gx{gi}"));
        g.f(OpQm31Mul);
        g.pick(&format!("e{gi}"));
        g.pick(&format!("gy{gi}"));
        g.f(OpQm31Mul);
        g.f(OpQm31Sub);
        g.name(&format!("f{gi}"));
        g.data(&eq_(ZERO));
        g.name(&format!("a{gi}"));
        g.data(&eq_(ZERO));
        g.name(&format!("mv{gi}"));
    }
    g.data(&eq_([0, 0, P - 2, 0]));
    g.name("p");
    for (i, r) in responses.iter().enumerate() {
        if i > 0 {
            g.take("p");
            g.pick("oqc");
            g.f(OpQm31Mul);
            g.name("p");
        }
        g.read(oods_block + (r.oods_offset - oods_block), 16);
        g.name("v");
        g.take(&format!("a{}", r.group));
        g.data(&[0; 8]);
        g.pick("v");
        g.substr(8, 16);
        g.cat();
        g.pick("p");
        g.f(OpQm31Mul);
        g.f(OpQm31Add);
        g.name(&format!("a{}", r.group));
        g.take(&format!("mv{}", r.group));
        g.take("v");
        g.pick("p");
        g.f(OpQm31Mul);
        g.f(OpQm31Add);
        g.name(&format!("mv{}", r.group));
    }
    g.drop_slot("p");
    for gi in 0..groups.len() {
        g.pick(&format!("d{gi}"));
        g.take(&format!("mv{gi}"));
        g.f(OpQm31Mul);
        g.pick(&format!("a{gi}"));
        g.take(&format!("gy{gi}"));
        g.f(OpQm31Mul);
        g.f(OpQm31Sub);
        g.name(&format!("b{gi}"));
        g.drop_slot(&format!("gx{gi}"));
    }
    g.data(&eq_(ONE));
    for gi in 0..groups.len() {
        g.pick(&format!("d{gi}"));
        g.f(OpQm31Mul);
    }
    g.inv();
    g.op(OpDrop, 1, None);
    for n in ["px", "py", "coeff", "z", "alpha"] {
        g.drop_slot(n);
    }

    g.section("DEEP coefficients per sample point");
    if debug {
        let pts: Vec<u8> = (0..n_queries).flat_map(|k| ept([u(&pf.dbg("query_x")[k]), u(&pf.dbg("query_y")[k])])).collect();
        g.data(&pts);
        g.name("dbg_pts");
        g.data(&fri_input_expected.iter().flat_map(|q| eq_(*q)).collect::<Vec<_>>());
        g.name("dbg_fri");
    }

    let n_groups = groups.len();
    g.repeat(n_queries, |g| {
        g.index();
        g.num(stride as i64);
        g.op(OpMul, 2, Some(0));
        g.num(q_base as i64);
        g.op(OpAdd, 2, Some(0));
        g.name("qb");
        g.pick("QW");
        g.index();
        g.num(4);
        g.op(OpMul, 2, Some(0));
        g.op(OpDup, 0, Some(0));
        g.num(4);
        g.op(OpAdd, 2, Some(0));
        g.op(OpSubstr, 3, Some(4));
        g.data(&[0]);
        g.cat();
        g.num(1i64 << log_n);
        g.op(OpMod, 2, Some(0));
        g.name("q");

        g.data(&ept(gen_pt(log_n + 1)));
        g.name("P");
        for i in 1..log_n {
            g.bit("q", i);
            g.iff(|g| {
                g.take("P");
                g.data(&ept(gen_pt(i)));
                g.f(OpQm31Mul);
                g.name("P");
            });
        }
        g.bit("q", 0);
        g.iff(|g| conj_top(g, "P"));
        if debug {
            g.pick("P");
            g.pick("dbg_pts");
            g.index();
            g.num(8);
            g.op(OpMul, 2, Some(0));
            g.op(OpDup, 0, Some(0));
            g.num(8);
            g.op(OpAdd, 2, Some(0));
            g.op(OpSubstr, 3, Some(8));
            g.check("query point");
        }

        for t in 0..4 {
            g.read_at("qb", ql.leaf[t], 4 * n_cols[t]);
            g.blake();
            g.pick("q");
            merkle_path(g, "qb", ql.path[t], log_n);
            match t {
                0 => g.pick("root"),
                1 => g.read(trace_root, 32),
                2 => g.read(interaction_root, 32),
                _ => g.read(composition_root, 32),
            }
            g.check(&format!("trace tree {t} root"));
        }

        for gi in 0..n_groups {
            g.data(&eq_(ZERO));
            g.name(&format!("S{gi}"));
        }
        g.data(&eq_([0, 0, P - 2, 0]));
        g.name("p");
        let leaf_pos: Vec<Vec<usize>> = (0..4)
            .map(|t| {
                let order = pf.leaf_order(t);
                let mut pos = vec![0; order.len()];
                for (i, &c) in order.iter().enumerate() {
                    pos[c] = i;
                }
                pos
            })
            .collect();
        for (i, r) in responses.iter().enumerate() {
            if i > 0 {
                g.take("p");
                g.pick("oqc");
                g.f(OpQm31Mul);
                g.name("p");
            }
            g.read_at("qb", ql.leaf[r.trace] + 4 * leaf_pos[r.trace][r.col], 4);
            g.pick("p");
            g.f(OpQm31Mul);
            g.take(&format!("S{}", r.group));
            g.f(OpQm31Add);
            g.name(&format!("S{}", r.group));
        }
        g.drop_slot("p");
        g.pick("P");
        g.substr(0, 4);
        g.name("qx");
        g.pick("P");
        g.substr(4, 8);
        g.name("qy");
        g.data(&eq_(ZERO));
        g.name("cur");
        for gi in 0..n_groups {
            g.pick(&format!("d{gi}"));
            g.pick("qx");
            g.f(OpQm31Mul);
            g.pick(&format!("e{gi}"));
            g.pick("qy");
            g.f(OpQm31Mul);
            g.pick(&format!("f{gi}"));
            g.f(OpQm31Add);
            g.f(OpQm31Sub);
            g.inv();
            g.pick(&format!("a{gi}"));
            g.pick("qy");
            g.f(OpQm31Mul);
            g.pick(&format!("b{gi}"));
            g.f(OpQm31Add);
            g.pick(&format!("d{gi}"));
            g.take(&format!("S{gi}"));
            g.f(OpQm31Mul);
            g.f(OpQm31Sub);
            g.f(OpQm31Mul);
            g.take("cur");
            g.f(OpQm31Add);
            g.name("cur");
        }
        g.drop_slot("qx");
        g.drop_slot("qy");
        if debug {
            g.pick("cur");
            g.pick("dbg_fri");
            g.index();
            g.num(16);
            g.op(OpMul, 2, Some(0));
            g.op(OpDup, 0, Some(0));
            g.num(16);
            g.op(OpAdd, 2, Some(0));
            g.op(OpSubstr, 3, Some(16));
            g.check("FRI input");
        }

        g.take("P");
        g.name("B");
        let mut shift = 0u32;
        let mut n_doubles = 0;
        for (l, &step) in steps.iter().enumerate() {
            if l == 0 {
                g.bit("q", 0);
                g.iff(|g| conj_top(g, "B"));
                for i in 1..step {
                    g.bit("q", i);
                    g.iff(|g| {
                        g.take("B");
                        g.data(&ept(conj(gen_pt(i))));
                        g.f(OpQm31Mul);
                        g.name("B");
                    });
                }
            } else {
                if n_doubles == 0 {
                    g.take("B");
                    g.name("B");
                }
                for _ in 0..n_doubles {
                    g.take("B");
                    g.op(OpDup, 0, Some(8));
                    g.f(OpQm31Mul);
                    g.name("B");
                }
                for i in 0..step {
                    g.bit("q", shift + i);
                    g.iff(|g| {
                        g.take("B");
                        g.data(&ept(conj(gen_pt(i + 1))));
                        g.f(OpQm31Mul);
                        g.name("B");
                    });
                }
            }
            n_doubles = if l == 0 { step - 1 } else { step };
            emit_twiddles(g, step, l == 0);

            g.pick("q");
            if shift > 0 {
                g.num(1i64 << shift);
                g.op(OpDiv, 2, Some(0));
            }
            g.num(1i64 << step);
            g.op(OpMod, 2, Some(0));
            g.num(16);
            g.op(OpMul, 2, Some(0));
            g.pick("qb");
            g.op(OpAdd, 2, Some(0));
            g.num(ql.fri_witness[l] as i64);
            g.op(OpAdd, 2, Some(0));
            g.read_dyn(16);
            g.take("cur");
            g.check("FRI coset value");

            let n = 1usize << step;
            let packed = step > 1 && log_n - shift >= 2;
            let leaves = if packed { n / 4 } else { n };
            for c in 0..leaves {
                g.read_at("qb", ql.fri_witness[l] + 16 * (n / leaves) * c, 16 * (n / leaves));
                g.blake();
            }
            let mut width = leaves;
            while width > 1 {
                for pair in 0..width / 2 {
                    g.roll(width - 1 - pair);
                    g.roll(width - 1 - pair);
                    g.cat();
                    g.blake();
                }
                width /= 2;
            }
            g.pick("q");
            g.num(1i64 << (shift + step));
            g.op(OpDiv, 2, Some(0));
            merkle_path(g, "qb", ql.fri_path[l], log_n - shift - step);
            g.read(fri_roots[l], 32);
            g.check(&format!("FRI layer {l} root"));

            for j in 0..n {
                g.read_at("qb", ql.fri_witness[l] + 16 * j, 16);
            }
            let mut len = n;
            for f in 0..step as usize {
                for j in (0..len / 2).rev() {
                    g.op(OpOver, 0, Some(16));
                    g.op(OpOver, 0, Some(16));
                    g.f(OpQm31Add);
                    g.op(OpRot, 0, None);
                    g.op(OpRot, 0, None);
                    let n_st = g.st.len();
                    g.st[n_st - 3..].rotate_left(1);
                    g.st[n_st - 3..].rotate_left(1);
                    g.f(OpQm31Sub);
                    g.pick(&format!("tw{f}_{j}"));
                    g.f(OpQm31Mul);
                    g.pick(&format!("fa{l}_{f}"));
                    g.f(OpQm31Mul);
                    g.f(OpQm31Add);
                    g.op(OpToAltStack, 1, None);
                }
                for _ in 0..len / 2 {
                    g.s.push(OpFromAltStack);
                    g.push(16);
                }
                len /= 2;
            }
            g.name("cur");
            drop_twiddles(g);
            shift += step;
        }
        g.read(last_layer_off, 16);
        g.take("cur");
        g.check("FRI last layer");
        g.drop_slot("B");
        g.drop_slot("q");
        g.drop_slot("qb");
    });

    g.section("query loop body (runs once per query)");
    let names: Vec<String> = g.st.iter().filter_map(|s| s.name.clone()).collect();
    for n in names {
        g.drop_slot(&n);
    }
    assert!(g.st.is_empty(), "unnamed leftovers on the stack: {:?}", g.st);
    g.num(1);

    let mut sig = G::new(false, &[]);
    sig.data(&root_bytes);
    sig.data(&output);
    let at = HashMap::from([
        ("interaction pow nonce", interaction_nonce),
        ("claimed sum", claimed_off),
        ("trace value at OODS", oods_offset[&("trace", 0)]),
        ("trace leaf", q_base + ql.leaf[1]),
        ("trace path", q_base + ql.path[2]),
        ("interaction leaf", q_base + ql.leaf[2]),
        ("FRI witness", q_base + ql.fri_witness[1] + 16 * (((queries[0] >> steps[0]) & ((1 << steps[1]) - 1)) ^ 1)),
        ("FRI path", q_base + ql.fri_path[0]),
        ("composition leaf", q_base + ql.leaf[3]),
        ("last layer", last_layer_off),
    ]);
    Built { redeem: g.s, sig_prefix: sig.s, payload: pl.b, checks: g.checks, sections: g.sections, at }
}

fn conj_top(g: &mut G, n: &str) {
    g.take(n);
    g.op(OpDup, 0, Some(8));
    g.substr(0, 4);
    g.swap();
    g.substr(4, 8);
    g.data(&e4(0));
    g.swap();
    g.f(OpQm31Sub);
    g.cat();
    g.name(n);
}

fn merkle_path(g: &mut G, base: &str, off: usize, depth: u32) {
    g.swap();
    if depth > 0 {
        g.repeat(depth as usize, |g| {
            g.pick(base);
            g.num(off as i64);
            g.op(OpAdd, 2, Some(0));
            g.index();
            g.num(32);
            g.op(OpMul, 2, Some(0));
            g.op(OpAdd, 2, Some(0));
            g.read_dyn(32);
            g.num(2);
            g.op(OpPick, 1, Some(0));
            g.num(2);
            g.op(OpMod, 2, Some(0));
            g.iff(|g| g.swap());
            g.cat();
            g.blake();
            g.swap();
            g.num(2);
            g.op(OpDiv, 2, Some(0));
            g.swap();
        });
    }
    g.swap();
    g.op(OpDrop, 1, None);
}

fn fri_twiddles(base: Pt, step: u32, circle: bool) -> Vec<Vec<u32>> {
    if circle && step == 1 {
        return vec![vec![minv(base[1])]];
    }
    let log = if circle { step - 1 } else { step };
    let coset = half_coset(base, log);
    let mut twiddles = vec![];
    let mut xs: Vec<u32> = coset.iter().map(|p| p[0]).collect();
    if circle {
        let ys: Vec<u32> = coset.iter().map(|p| minv(p[1])).collect();
        twiddles.push(ys.iter().flat_map(|y| [*y, msub(0, *y)]).collect());
    }
    let folds = if circle { step - 1 } else { step };
    for f in 0..folds {
        let inv: Vec<u32> = xs.iter().map(|x| minv(*x)).collect();
        twiddles.push(inv);
        if f != folds - 1 {
            xs = xs.iter().step_by(2).map(|x| double_x(*x)).collect();
        }
    }
    twiddles
}

fn half_coset(base: Pt, log_size: u32) -> Vec<Pt> {
    let g = gen_pt(log_size);
    let mut pts = vec![base];
    for _ in 1..(1usize << (log_size - 1)) {
        let last = *pts.last().unwrap();
        pts.push(cmul(last, g));
    }
    let bits = log_size - 1;
    let mut out = pts.clone();
    for (i, p) in pts.iter().enumerate() {
        let r = if bits == 0 { 0 } else { i.reverse_bits() >> (usize::BITS - bits) };
        out[r] = *p;
    }
    out
}

fn emit_twiddles(g: &mut G, step: u32, circle: bool) {
    if circle && step == 1 {
        g.pick("B");
        g.substr(4, 8);
        g.inv();
        g.name("tw0_0");
        return;
    }
    let log = if circle { step - 1 } else { step };
    let n_pts = 1usize << (log - 1);
    let generator = gen_pt(log);
    g.pick("B");
    g.name("hc0");
    for i in 1..n_pts {
        g.pick(&format!("hc{}", i - 1));
        g.data(&ept(generator));
        g.f(OpQm31Mul);
        g.name(&format!("hc{i}"));
    }
    let bits = log - 1;
    let inverse = |g: &mut G, name: &str| {
        g.inv();
        g.name(name);
    };
    let mut fold = 0;
    if circle {
        for m in 0..n_pts {
            g.pick(&format!("hc{}", rev_inv(m, bits)));
            g.substr(4, 8);
            inverse(g, &format!("tw0_{}", 2 * m));
            g.data(&e4(0));
            g.pick(&format!("tw0_{}", 2 * m));
            g.f(OpQm31Sub);
            g.name(&format!("tw0_{}", 2 * m + 1));
        }
        fold = 1;
    }
    for m in 0..n_pts {
        g.pick(&format!("hc{}", rev_inv(m, bits)));
        g.substr(0, 4);
        g.name(&format!("x{m}"));
    }
    let mut xs: Vec<String> = (0..n_pts).map(|m| format!("x{m}")).collect();
    let folds = if circle { step - 1 } else { step };
    for f in 0..folds {
        for (j, x) in xs.iter().enumerate() {
            g.pick(x);
            inverse(g, &format!("tw{}_{j}", fold + f as usize));
        }
        if f != folds - 1 {
            let next: Vec<String> = xs.iter().step_by(2).map(|x| format!("{x}d")).collect();
            for (x, nx) in xs.iter().step_by(2).zip(&next) {
                g.pick(x);
                g.op(OpDup, 0, Some(4));
                g.f(OpQm31Mul);
                g.op(OpDup, 0, Some(4));
                g.f(OpQm31Add);
                g.data(&e4(1));
                g.f(OpQm31Sub);
                g.name(nx);
            }
            for x in &xs {
                g.drop_slot(x);
            }
            xs = next;
        }
    }
    for x in &xs {
        g.drop_slot(x);
    }
    for i in 0..n_pts {
        g.drop_slot(&format!("hc{i}"));
    }
}

fn rev_inv(m: usize, bits: u32) -> usize {
    if bits == 0 { 0 } else { m.reverse_bits() >> (usize::BITS - bits) }
}

fn drop_twiddles(g: &mut G) {
    let names: Vec<String> = g.st.iter().filter_map(|s| s.name.clone()).filter(|n| n.starts_with("tw")).collect();
    for n in names {
        g.drop_slot(&n);
    }
}

fn emit_ir(g: &mut G, ir: &[Value], oods_offset: &HashMap<(&str, usize), usize>, claimed_off: usize) {
    let mut last_use: HashMap<u64, usize> = HashMap::new();
    for (i, op) in ir.iter().enumerate() {
        for side in ["a", "b"] {
            if let Some(v) = op[side]["d"].as_u64() {
                last_use.insert(v, i);
            }
        }
    }
    let operand = |g: &mut G, r: &Value, i: usize, keep: bool| {
        if let Some(v) = r["d"].as_u64() {
            let name = format!("v{v}");
            if last_use[&v] == i && !keep { g.take(&name) } else { g.pick(&name) }
        } else if let Some(c) = r.get("c") {
            let c = qv(c);
            if c[1..] == [0; 3] {
                g.data(&e4(c[0]));
            } else if c[2..] == [0; 2] {
                g.data(&ept([c[0], c[1]]));
            } else {
                g.data(&eq_(c));
            }
        } else {
            let name = r["i"].as_str().unwrap();
            let k = r["k"].as_u64().unwrap() as usize;
            match name {
                "pre" | "trace" | "int" | "intp" | "comp" => g.read(oods_offset[&(name, k)], 16),
                "cs" => g.read(claimed_off + 16 * k, 16),
                _ => g.pick(name),
            }
        }
    };
    let mut max_live = 0;
    for (i, op) in ir.iter().enumerate() {
        match op["op"].as_str().unwrap() {
            "hint" => {
                let o = &op["o"];
                let (x, product) = ir[i..]
                    .iter()
                    .find_map(|m| {
                        (m["op"] == "mul" && (m["a"]["d"] == *o || m["b"]["d"] == *o))
                            .then(|| (if m["a"]["d"] == *o { m["b"].clone() } else { m["a"].clone() }, m["o"].clone()))
                    })
                    .expect("hint without its inverse constraint");
                let one = serde_json::json!({"c": [1, 0, 0, 0]});
                assert!(
                    ir.iter().any(|e| e["op"] == "eq"
                        && ((e["a"]["d"] == product && e["b"] == one) || (e["b"]["d"] == product && e["a"] == one))),
                    "hint {o} is not an inverse"
                );
                operand(g, &x, i, true);
                g.inv();
                g.name(&format!("v{o}"));
            }
            "eq" => {
                let same = op["a"]["d"].is_u64() && op["a"]["d"] == op["b"]["d"];
                operand(g, &op["a"], i, same);
                g.widen();
                operand(g, &op["b"], i, false);
                g.widen();
                g.check("composition gate equality");
            }
            kind => {
                let same = op["a"]["d"].is_u64() && op["a"]["d"] == op["b"]["d"];
                operand(g, &op["a"], i, same);
                operand(g, &op["b"], i, false);
                match kind {
                    "add" => g.f(OpQm31Add),
                    "sub" => g.f(OpQm31Sub),
                    "mul" => g.f(OpQm31Mul),
                    "pmul" => pointwise_mul(g),
                    other => panic!("unknown gate {other}"),
                }
                g.name(&format!("v{}", op["o"]));
            }
        }
        max_live = max_live.max(g.st.len());
    }
    let dead: Vec<String> = g.st.iter().filter_map(|s| s.name.clone()).filter(|n| n.starts_with('v')).collect();
    for n in dead {
        g.drop_slot(&n);
    }
    eprintln!("composition IR: {} ops, peak stack {max_live}", ir.len());
}

fn pointwise_mul(g: &mut G) {
    g.widen();
    g.name("pb");
    g.widen();
    g.name("pa");
    for c in 0..4 {
        g.pick("pa");
        g.substr(4 * c, 4 * c + 4);
        g.pick("pb");
        g.substr(4 * c, 4 * c + 4);
        g.f(OpQm31Mul);
        if c > 0 {
            g.cat();
        }
    }
    g.drop_slot("pa");
    g.drop_slot("pb");
}

struct Run {
    result: Result<(), TxScriptError>,
    script_units: u64,
    tx: Transaction,
}

fn run(b: &Built, payload: &[u8]) -> Run {
    let spk = pay_to_script_hash_script(&b.redeem);
    let mut sig_script = b.sig_prefix.clone();
    G::raw_data(&mut sig_script, &b.redeem);
    let utxo = UtxoEntry::new(1_000_000_000, spk.clone(), 0, false, None);
    let outpoint = TransactionOutpoint::new(TransactionId::from_bytes([7; 32]), 0);
    let input = TransactionInput::new_with_compute_budget(outpoint, sig_script, u64::MAX, 0);
    let output = TransactionOutput { value: 999_000_000, script_public_key: spk, covenant: None };
    let mut tx = Transaction::new(1, vec![input], vec![output], 0, SUBNETWORK_ID_NATIVE, 0, payload.to_vec());

    let cache = Cache::new(10_000);
    let reused = SigHashReusedValuesUnsync::new();
    let ctx = EngineCtx::new(&cache).with_reused(&reused);
    let populated = MutableTransaction::with_entries(tx.clone(), vec![utxo.clone()]);
    let verifiable = populated.as_verifiable();
    let mut vm = TxScriptEngine::from_transaction_input_with_script_units_limit(
        &verifiable,
        &tx.inputs[0],
        0,
        &utxo,
        ctx,
        Default::default(),
        ScriptUnits(u64::MAX),
    );
    let result = vm.execute();
    let script_units = vm.used_script_units().0;
    let budget = script_units.div_ceil(SCRIPT_UNITS_PER_COMPUTE_BUDGET_UNIT);
    tx.inputs[0].compute_commit = ComputeCommit::ComputeBudget(ComputeBudget(u16::try_from(budget).expect("budget fits u16")));
    Run { result, script_units, tx }
}

fn explain(b: &Built, r: &Result<(), TxScriptError>) -> String {
    match r {
        Err(TxScriptError::OutOfBoundsSubstring(start, _, _)) if *start as i64 >= FAIL_BASE => {
            let id = ((*start as i64 - FAIL_BASE) / 2) as usize;
            format!("debug check #{id} failed: {}", b.checks[id])
        }
        other => format!("{other:?}"),
    }
}

fn fits(value: u64, limit: u64) -> &'static str {
    if value <= limit { "fits" } else { "exceeds" }
}

#[test]
fn stwo_cairo_proof_verifies_in_txscript() {
    let path = std::env::var("STWO_PROOF_JSON")
        .ok()
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| concat!(env!("CARGO_MANIFEST_DIR"), "/test-data/stwo/recursion_proof_b1_q70.json").to_string());
    let pf = Proof { j: serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap() };

    let dbg = build(&pf, true);
    let r = run(&dbg, &dbg.payload);
    assert!(r.result.is_ok(), "debug verifier: {}", explain(&dbg, &r.result));

    for (what, expected_check) in [
        ("interaction pow nonce", "proof of work"),
        ("claimed sum", "logup sum"),
        ("trace value at OODS", "composition gate equality"),
        ("trace leaf", "trace tree 1 root"),
        ("trace path", "trace tree 2 root"),
        ("interaction leaf", "trace tree 2 root"),
        ("FRI witness", "FRI layer 1 root"),
        ("FRI path", "FRI layer 0 root"),
        ("composition leaf", "trace tree 3 root"),
        ("last layer", "proof of work"),
    ] {
        let mut bad = dbg.payload.clone();
        bad[dbg.at[what]] ^= 1;
        let err = explain(&dbg, &run(&dbg, &bad).result);
        assert!(err.ends_with(expected_check), "tampered {what}: expected `{expected_check}` to fail, got {err}");
    }

    let b = build(&pf, false);
    let run_ok = run(&b, &b.payload);
    assert_eq!(run_ok.result, Ok(()), "release verifier rejected a valid proof");
    for (what, at) in [("salt", 0), ("a trace leaf", b.payload.len() - 1), ("the middle", b.payload.len() / 2)] {
        let mut bad = b.payload.clone();
        bad[at] ^= 1;
        assert!(run(&b, &bad).result.is_err(), "a flipped byte in {what} must be rejected");
    }

    let calc = MassCalculator::new_with_consensus_params(&MAINNET_PARAMS);
    let masses = calc.calc_non_contextual_masses(&run_ok.tx);
    let limits = MAINNET_PARAMS.block_mass_limits;
    let sig_len = run_ok.tx.inputs[0].signature_script.len();
    let n_queries = pf.c("n_queries");
    println!("blowup 2^{}, {} queries, {} pow bits", pf.c("log_blowup"), n_queries, pf.c("pow_bits"));
    println!("verifier script: {} bytes", b.redeem.len());
    println!("proof payload: {} bytes", b.payload.len());
    let sig_limit = MAINNET_PARAMS.max_signature_script_len;
    println!("signature script: {sig_len} bytes, limit {sig_limit}, {}", fits(sig_len as u64, sig_limit as u64));
    println!("script units: {}", run_ok.script_units);
    println!("compute mass: {}, block limit {}, {}", masses.compute_mass, limits.compute, fits(masses.compute_mass, limits.compute));
    println!(
        "transient mass: {}, block limit {}, {}",
        masses.transient_mass,
        limits.transient,
        fits(masses.transient_mass, limits.transient)
    );
    let mut prev = 0;
    for (name, end) in &b.sections {
        println!("{name}: {} bytes", end - prev);
        prev = *end;
    }
    println!("debug script: {} bytes, {} checks", dbg.redeem.len(), dbg.checks.len());
}

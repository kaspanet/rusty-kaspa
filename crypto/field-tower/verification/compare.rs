use concrete::Base;

include!("../tests/support/mod17.rs");

// The adapter delegates every operation to the test suite's shared backend.
struct OriginalBase(Mod17);

impl original::Base for OriginalBase {
    type E = u8;

    fn width(&self) -> usize {
        self.0.width()
    }

    fn decode(&self, bytes: &[u8]) -> Option<u8> {
        self.0.decode(bytes)
    }

    fn encode(&self, value: &u8, out: &mut Vec<u8>) {
        self.0.encode(value, out);
    }

    fn zero(&self) -> u8 {
        self.0.zero()
    }

    fn add(&self, a: &u8, b: &u8) -> u8 {
        self.0.add(a, b)
    }

    fn sub(&self, a: &u8, b: &u8) -> u8 {
        self.0.sub(a, b)
    }

    fn mul(&self, a: &u8, b: &u8) -> u8 {
        self.0.mul(a, b)
    }
}

struct TowerPair<'a> {
    descriptor: &'a [u8],
    original: original::Tower<OriginalBase, u8>,
    concrete: concrete::Tower<Mod17, u8>,
}

impl<'a> TowerPair<'a> {
    fn new(descriptor: &'a [u8]) -> Self {
        let original = original::Tower::new(OriginalBase(Mod17), descriptor)
            .unwrap_or_else(|e| panic!("original rejected {descriptor:?}: {e:?}"));
        let concrete = concrete::Tower::new(Mod17, descriptor).unwrap_or_else(|e| panic!("concrete rejected {descriptor:?}: {e:?}"));
        Self { descriptor, original, concrete }
    }

    fn compare_mul(&mut self, a: &[u8], b: &[u8]) {
        let descriptor = self.descriptor;
        let original = self
            .original
            .apply(original::FieldOp::Mul, a, b)
            .unwrap_or_else(|e| panic!("original failed at {descriptor:?}, {a:?} * {b:?}: {e:?}"));
        let concrete = self
            .concrete
            .apply(concrete::FieldOp::Mul, a, b)
            .unwrap_or_else(|e| panic!("concrete failed at {descriptor:?}, {a:?} * {b:?}: {e:?}"));
        assert_eq!(original, concrete, "difference at {descriptor:?}, {a:?} * {b:?}");
        assert_eq!(concrete.len(), a.len().max(b.len()), "wrong width at {descriptor:?}, {a:?} * {b:?}");
        assert!(concrete.iter().all(|&v| v < 17), "noncanonical output at {descriptor:?}, {a:?} * {b:?}");
    }
}

fn quadratic_comparisons() -> [u64; 3] {
    let operands: Vec<_> = (0..17).flat_map(|low| (0..17).map(move |high| [low, high])).collect();
    let mut counts = [0; 3];
    for r0 in 0..17 {
        for r1 in 0..17 {
            let descriptor = [2, r0, r1];
            let mut towers = TowerPair::new(&descriptor);
            let nonzero_terms = usize::from(r0 != 0) + usize::from(r1 != 0);
            for a in &operands {
                for b in &operands {
                    towers.compare_mul(a, b);
                    counts[nonzero_terms] += 1;
                }
            }
        }
    }
    counts
}

fn coefficients(state: &mut u64, width: usize) -> Vec<u8> {
    (0..width)
        .map(|_| {
            *state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            ((*state >> 32) % 17) as u8
        })
        .collect()
}

fn tower_comparisons() -> u64 {
    let towers: &[(&[u8], &[usize])] = &[
        (&[3, 2, 4, 5], &[1, 3]),
        (&[3, 0, 0, 7], &[1, 3]),
        (&[2, 3, 0, 2, 1, 1, 0, 0], &[1, 2, 4]),
        (&[2, 4, 5, 3, 1, 2, 0, 0, 8, 9], &[1, 2, 6]),
        (&[3, 3, 5, 1, 2, 0, 2, 0, 5, 0, 2], &[1, 3, 6]),
        (&[2, 3, 0, 3, 1, 2, 0, 0, 8, 9, 2, 1, 3, 0, 5, 0, 2, 2, 7, 0, 0, 1, 6], &[1, 2, 6, 12]),
    ];
    let mut state = 0x6479_f195_8b0e_2119;
    let mut comparisons = 0;
    for &(descriptor, widths) in towers {
        let mut tower = TowerPair::new(descriptor);
        for &left_width in widths {
            for &right_width in widths {
                tower.compare_mul(&vec![0; left_width], &vec![16; right_width]);
                tower.compare_mul(&vec![16; left_width], &vec![16; right_width]);
                for _ in 0..512 {
                    let a = coefficients(&mut state, left_width);
                    let b = coefficients(&mut state, right_width);
                    tower.compare_mul(&a, &b);
                }
                comparisons += 514;
            }
        }
    }
    comparisons
}

fn main() {
    let [zero, sparse, dense] = quadratic_comparisons();
    let towers = tower_comparisons();
    println!("quadratic: {zero} zero + {sparse} sparse + {dense} dense");
    println!("cubic, mixed-level, and recursive towers: {towers}");
    println!("total: {} matched products", zero + sparse + dense + towers);
}

#![cfg(feature = "residues")]

use kaspa_field_tower::{DefineError, FieldOp, ResidueTower, TowerError};

#[test]
fn rejects_invalid_moduli_before_decoding_the_descriptor() {
    for p in [&[][..], &[0], &[1], &[10, 0], &[1; 513]] {
        assert!(matches!(ResidueTower::define(p, &[2]), Err(DefineError::InvalidModulus)));
    }
    assert!(matches!(ResidueTower::define(&[10], &[2]), Err(DefineError::Tower(TowerError::MalformedExtension))));
    assert!(matches!(ResidueTower::define(&[10], &[2, 10, 0]), Err(DefineError::Tower(TowerError::NonCanonicalElement))));
}

#[test]
fn even_moduli_use_the_encoded_width_and_survive_operand_errors() {
    for width in 1..=512 {
        // p = 2^(8 * width) - 2. The square of p - 1 is 1 modulo p.
        let mut p = vec![0xff; width];
        p[0] = 0xfe;
        let mut minus_one = p.clone();
        minus_one[0] -= 1;
        let mut one = vec![0; width];
        one[0] = 1;

        let mut tower = ResidueTower::define(&p, &[]).unwrap();
        assert_eq!(tower.operation_counts(FieldOp::Mul, width), Ok((1, 1)));
        assert_eq!(tower.apply(FieldOp::Mul, &p, &one[1..]), Err(TowerError::InvalidOperandWidth));
        assert_eq!(tower.apply(FieldOp::Mul, &p, &one), Err(TowerError::NonCanonicalElement));
        assert_eq!(tower.apply(FieldOp::Mul, &minus_one, &minus_one).unwrap(), one);
        assert_eq!(tower.apply(FieldOp::Add, &minus_one, &one).unwrap(), vec![0; width]);
    }
}

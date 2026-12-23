// This backend also supplies the concrete coefficient operations for the Anneal capture.
pub struct Mod17;

impl Base for Mod17 {
    type E = u8;

    fn width(&self) -> usize {
        1
    }

    fn decode(&self, bytes: &[u8]) -> Option<u8> {
        match bytes {
            [value] if *value < 17 => Some(*value),
            _ => None,
        }
    }

    fn encode(&self, e: &u8, out: &mut Vec<u8>) {
        out.push(*e);
    }

    fn zero(&self) -> u8 {
        0
    }

    fn add(&self, a: &u8, b: &u8) -> u8 {
        ((*a as u16 + *b as u16) % 17) as u8
    }

    fn sub(&self, a: &u8, b: &u8) -> u8 {
        ((*a as u16 + 17 - *b as u16) % 17) as u8
    }

    fn mul(&self, a: &u8, b: &u8) -> u8 {
        ((*a as u16 * *b as u16) % 17) as u8
    }
}

#[derive(Default)]
pub struct Framer {
    pub buffer: Vec<u8>,
    pub last_log_time: f64,
}

pub fn checksum(data: &[u8]) -> [u8; 2] {
    let mut a = 0u8;
    let mut b = 0u8;
    for value in data {
        a = a.wrapping_add(*value);
        b = b.wrapping_add(a);
    }
    [a, b]
}
impl Framer {
    pub fn reset(&mut self) {
        self.buffer.clear();
    }
    pub fn add_data(&mut self, time: f64, incoming: &[u8]) -> Vec<Vec<u8>> {
        self.last_log_time = time;
        let mut frames = Vec::new();
        if incoming.is_empty() {
            return frames;
        }
        self.buffer.extend_from_slice(incoming);
        loop {
            if self.buffer.len() < 2 {
                break;
            }
            let Some(start) = self
                .buffer
                .windows(2)
                .position(|bytes| bytes == [0xb5, 0x62])
            else {
                // Preserve a partial sync prefix across reads after dropping noise.
                let trailing_sync = self.buffer.last() == Some(&0xb5);
                self.buffer.clear();
                if trailing_sync {
                    self.buffer.push(0xb5);
                }
                break;
            };
            self.buffer.drain(..start);
            if self.buffer.len() < 6 {
                break;
            }
            let size = usize::from(u16::from_le_bytes([self.buffer[4], self.buffer[5]])) + 8;
            if self.buffer.len() < size {
                break;
            }
            if checksum(&self.buffer[2..size - 2]) == self.buffer[size - 2..size] {
                frames.push(self.buffer.drain(..size).collect());
            } else {
                self.buffer.remove(0);
            }
        }
        frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ubx_keeps_partial_sync_and_rejects_corruption() {
        let poll = [0xb5, 0x62, 0x01, 0x07, 0, 0, 0x08, 0x19];
        let mut corrupt = poll;
        corrupt[7] ^= 1;
        for cut in 0..poll.len() {
            let mut frames = Framer::default();
            let mut prefix = vec![0x12, 0x34];
            prefix.extend(corrupt);
            prefix.extend(&poll[..cut]);
            assert!(frames.add_data(1., &prefix).is_empty());
            assert_eq!(frames.add_data(2., &poll[cut..]), vec![poll.to_vec()]);
            assert!(frames.buffer.is_empty());
        }
    }
}

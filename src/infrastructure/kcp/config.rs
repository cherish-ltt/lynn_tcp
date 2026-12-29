use super::KCP_HEADER_OVERHEAD;

/// Optional KCP session settings. KCP is plaintext and does not authenticate peers.
#[derive(Clone, Debug)]
pub struct KcpConfig {
    /// Maximum silence without a valid peer packet; must be nonzero.
    pub idle_timeout_secs: u64,
    /// Low-level KCP settings. Message mode is required by this adapter.
    pub protocol: kcp_ovo::KcpConfig,
    /// Maximum bytes read from the local stream per KCP message; must be nonzero.
    pub chunk_size: usize,
    /// Capacity in bytes of the in-memory stream duplex buffer; must be nonzero.
    pub buffer_size: usize,
    /// Capacity of the listener's per-session datagram queue; must be nonzero.
    pub packet_queue_size: usize,
}

impl Default for KcpConfig {
    fn default() -> Self {
        Self {
            idle_timeout_secs: 60,
            protocol: kcp_ovo::KcpConfig {
                interval: 10,
                ..kcp_ovo::KcpConfig::fast_mode()
            },
            chunk_size: 16 * 1024,
            buffer_size: 64 * 1024,
            packet_queue_size: 128,
        }
    }
}

impl KcpConfig {
    /// Uses the upstream normal preset instead of the default custom fast preset.
    pub fn normal_mode() -> Self {
        Self {
            protocol: kcp_ovo::KcpConfig::normal_mode(),
            ..Self::default()
        }
    }

    pub(crate) fn validate(&self) -> crate::Result<()> {
        if self.idle_timeout_secs == 0 {
            return Err(crate::LynnError::config("KCP idle timeout must be nonzero"));
        }
        if self.protocol.stream_mode {
            return Err(crate::LynnError::config(
                "KCP stream_mode removes message boundaries required by the Lynn session envelope",
            ));
        }
        if self.chunk_size == 0 {
            return Err(crate::LynnError::config(
                "KCP chunk_size must be greater than zero",
            ));
        }
        if self.buffer_size == 0 {
            return Err(crate::LynnError::config(
                "KCP buffer_size must be greater than zero",
            ));
        }
        if self.packet_queue_size == 0 {
            return Err(crate::LynnError::config(
                "KCP packet_queue_size must be greater than zero",
            ));
        }
        let mtu = self.protocol.mtu;
        let min_mtu = (KCP_HEADER_OVERHEAD + 1) as u32;
        if !(min_mtu..=65507).contains(&mtu) {
            return Err(crate::LynnError::config(format!(
                "KCP mtu must be in 25..=65507 (got {mtu}; 24-byte KCP header plus UDP payload limit)"
            )));
        }
        if self.protocol.interval == 0 {
            return Err(crate::LynnError::config(
                "KCP interval must be greater than zero milliseconds (got 0; expected >= 1)",
            ));
        }
        if self.protocol.fastresend < 0 {
            return Err(crate::LynnError::config(format!(
                "KCP fastresend must be zero or greater (got {}; 0 disables fast retransmit)",
                self.protocol.fastresend
            )));
        }
        if self.protocol.snd_wnd == 0 {
            return Err(crate::LynnError::config(
                "KCP snd_wnd must be greater than zero (got 0; expected >= 1)",
            ));
        }
        if self.protocol.rcv_wnd == 0 {
            return Err(crate::LynnError::config(
                "KCP rcv_wnd must be greater than zero (got 0; expected >= 1)",
            ));
        }
        let mss = (mtu as usize) - KCP_HEADER_OVERHEAD;
        let fragments = (self.chunk_size as u128 + 1).div_ceil(mss as u128);
        if fragments > 255 {
            return Err(crate::LynnError::config(format!(
                "KCP chunk_size {} with mtu {mtu} needs {fragments} fragments; maximum is 255 (increase mtu or reduce chunk_size)",
                self.chunk_size
            )));
        }
        if usize::from(self.protocol.rcv_wnd) < fragments as usize {
            return Err(crate::LynnError::config(format!(
                "KCP rcv_wnd must be at least {fragments} (got {}) to receive one {}-byte chunk at mtu {mtu}",
                self.protocol.rcv_wnd, self.chunk_size
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_normal_and_custom_options_are_explicit_and_validated() {
        let fast = KcpConfig::default();
        assert!(fast.protocol.nodelay && fast.protocol.nocwnd);
        assert_eq!(fast.protocol.interval, 10);
        assert_eq!(fast.protocol.fastresend, 2);
        assert!(!fast.protocol.stream_mode);
        assert_eq!(fast.chunk_size, 16 * 1024);
        assert_eq!(fast.buffer_size, 64 * 1024);
        assert_eq!(fast.packet_queue_size, 128);
        fast.validate().unwrap();
        let normal = KcpConfig::normal_mode();
        assert!(!normal.protocol.nodelay && !normal.protocol.nocwnd);
        assert_eq!(normal.protocol.interval, 100);
        assert_eq!(normal.protocol.fastresend, 0);
        normal.validate().unwrap();
        for field in 0..12 {
            let mut config = fast.clone();
            match field {
                0 => config.protocol.stream_mode = true,
                1 => config.protocol.interval = 0,
                2 => config.protocol.mtu = 24,
                3 => config.protocol.mtu = 65508,
                4 => config.protocol.fastresend = -1,
                5 => config.protocol.snd_wnd = 0,
                6 => config.protocol.rcv_wnd = 0,
                7 => config.protocol.rcv_wnd = 11,
                8 => config.chunk_size = 0,
                9 => config.buffer_size = 0,
                10 => config.packet_queue_size = 0,
                _ => config.protocol.mtu = 25,
            }
            assert!(config.validate().is_err(), "field {field} must be rejected");
        }
        let mut custom = fast;
        custom.protocol.mtu = 1500;
        custom.protocol.interval = 6000;
        custom.protocol.fastresend = 0;
        custom.protocol.snd_wnd = 1;
        custom.protocol.rcv_wnd = 12;
        custom.validate().unwrap();
        let mut small_chunk = KcpConfig::default();
        small_chunk.protocol.mtu = 1500;
        small_chunk.protocol.rcv_wnd = 1;
        small_chunk.chunk_size = 1000;
        small_chunk.validate().unwrap();
    }
}

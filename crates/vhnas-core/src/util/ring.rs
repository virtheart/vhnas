//! 固定容量环形缓冲（监控趋势数据）。
//!
//! 单写多读：写入由后台采样任务完成（&mut self 或内部 Mutex），
//! 读取快照供 /api/system/metrics。容量固定，无堆增长。

/// 固定容量环形缓冲。
pub struct RingBuffer<T: Copy + Default + Clone> {
    buf: Vec<T>,
    head: usize,
    len: usize,
    cap: usize,
}

impl<T: Copy + Default + Clone> RingBuffer<T> {
    /// 创建指定容量的环形缓冲。
    #[must_use]
    pub fn new(cap: usize) -> Self {
        Self {
            buf: vec![T::default(); cap],
            head: 0,
            len: 0,
            cap,
        }
    }

    /// 追加一个样本（覆盖最旧数据）。
    pub fn push(&mut self, v: T) {
        self.buf[self.head] = v;
        self.head = (self.head + 1) % self.cap;
        if self.len < self.cap {
            self.len += 1;
        }
    }

    /// 当前样本数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// 按时间顺序（旧→新）快照全部样本。
    #[must_use]
    pub fn snapshot(&self) -> Vec<T> {
        let start = (self.head + self.cap - self.len) % self.cap;
        (0..self.len)
            .map(|i| self.buf[(start + i) % self.cap])
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_and_orders() {
        let mut rb: RingBuffer<u64> = RingBuffer::new(3);
        for v in [1u64, 2, 3] {
            rb.push(v);
        }
        assert_eq!(rb.snapshot(), vec![1, 2, 3]);
        rb.push(4);
        assert_eq!(rb.snapshot(), vec![2, 3, 4]);
        rb.push(5);
        assert_eq!(rb.snapshot(), vec![3, 4, 5]);
        assert_eq!(rb.len(), 3);
    }

    #[test]
    fn empty_and_partial() {
        let mut rb: RingBuffer<u64> = RingBuffer::new(4);
        assert!(rb.is_empty());
        assert_eq!(rb.snapshot(), Vec::<u64>::new());
        rb.push(9);
        assert_eq!(rb.snapshot(), vec![9]);
    }
}

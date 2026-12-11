use alloc::{
    alloc::{alloc, dealloc, handle_alloc_error, Layout},
    vec::Vec,
};
use core::{
    cell::{Cell, UnsafeCell},
    ptr::{self, NonNull},
    sync::atomic::{AtomicPtr, Ordering},
};

const ALIGN: usize = 16;
const CLASSES: usize = 32;
const MAX_BLOCK: usize = CLASSES * ALIGN;
const CHUNK: usize = 16 * 1024;

/// Recycles task allocations so spawning rarely reaches the global allocator.
///
/// Blocks are carved from chunks in 16 byte size classes; larger or over-aligned layouts use the
/// global allocator directly. Allocating and [`Arena::trim`] require the runtime lock, freeing
/// works from any thread.
pub(crate) struct Arena {
    classes: [Class; CLASSES],
    chunks: UnsafeCell<Vec<NonNull<u8>>>,
}

struct Class {
    /// Blocks ready for reuse. Only touched under the runtime lock.
    free: Cell<*mut Block>,
    /// Blocks freed from any thread, moved to `free` in one go when it runs dry.
    returned: AtomicPtr<Block>,
    /// Unused part of this class's newest chunk. Only touched under the runtime lock.
    bump: Cell<*mut u8>,
    end: Cell<*mut u8>,
}

struct Block {
    next: *mut Block,
}

// SAFETY: the cells are only accessed under the runtime lock, `returned` is atomic.
unsafe impl Send for Arena {}
// SAFETY: as above.
unsafe impl Sync for Arena {}

impl Arena {
    pub fn new() -> Self {
        Self {
            classes: core::array::from_fn(|_| Class {
                free: Cell::new(ptr::null_mut()),
                returned: AtomicPtr::new(ptr::null_mut()),
                bump: Cell::new(ptr::null_mut()),
                end: Cell::new(ptr::null_mut()),
            }),
            chunks: UnsafeCell::new(Vec::new()),
        }
    }

    fn class(layout: Layout) -> Option<usize> {
        (layout.align() <= ALIGN && layout.size() <= MAX_BLOCK)
            .then(|| layout.size().max(1).div_ceil(ALIGN) - 1)
    }

    /// # Safety
    /// Requires the runtime lock.
    pub unsafe fn alloc(&self, layout: Layout) -> NonNull<u8> {
        let Some(index) = Self::class(layout) else {
            return global_alloc(layout);
        };
        let class = &self.classes[index];
        if class.free.get().is_null() {
            class
                .free
                .set(class.returned.swap(ptr::null_mut(), Ordering::Acquire));
        }
        if let Some(block) = NonNull::new(class.free.get()) {
            // SAFETY: blocks on the free list are unused and start with a `Block`.
            class.free.set(unsafe { block.as_ref().next });
            return block.cast();
        }

        let size = (index + 1) * ALIGN;
        if class.end.get().addr() - class.bump.get().addr() < size {
            let chunk = global_alloc(chunk_layout());
            // SAFETY: requires the runtime lock, like every other access to `chunks`.
            unsafe { (*self.chunks.get()).push(chunk) };
            class.bump.set(chunk.as_ptr());
            // SAFETY: one past the end of the chunk.
            class.end.set(unsafe { chunk.as_ptr().add(CHUNK) });
        }
        let block = class.bump.get();
        // SAFETY: the check above left at least `size` bytes in the chunk.
        class.bump.set(unsafe { block.add(size) });
        // SAFETY: points into a live chunk.
        unsafe { NonNull::new_unchecked(block) }
    }

    /// # Safety
    /// `ptr` must come from [`Arena::alloc`] on this arena with the same layout, and must not be
    /// used afterwards.
    pub unsafe fn free(&self, ptr: NonNull<u8>, layout: Layout) {
        let Some(index) = Self::class(layout) else {
            // SAFETY: allocated by `global_alloc` with this layout.
            return unsafe { dealloc(ptr.as_ptr(), layout) };
        };
        let returned = &self.classes[index].returned;
        let block = ptr.cast::<Block>().as_ptr();
        let mut head = returned.load(Ordering::Relaxed);
        loop {
            // SAFETY: the block is ours until it is published below.
            unsafe { block.write(Block { next: head }) };
            match returned.compare_exchange_weak(head, block, Ordering::Release, Ordering::Relaxed)
            {
                Ok(_) => return,
                Err(current) => head = current,
            }
        }
    }

    /// Releases every chunk back to the global allocator.
    ///
    /// # Safety
    /// Requires the runtime lock and that no block is allocated, including from other threads.
    pub unsafe fn trim(&self) {
        // SAFETY: requires the runtime lock.
        let chunks = unsafe { &mut *self.chunks.get() };
        if chunks.is_empty() {
            return;
        }
        for class in &self.classes {
            class.free.set(ptr::null_mut());
            class.returned.store(ptr::null_mut(), Ordering::Relaxed);
            class.bump.set(ptr::null_mut());
            class.end.set(ptr::null_mut());
        }
        for chunk in chunks.drain(..) {
            // SAFETY: allocated by `global_alloc` with this layout and no longer in use.
            unsafe { dealloc(chunk.as_ptr(), chunk_layout()) };
        }
    }
}

#[cfg(test)]
impl Arena {
    pub fn chunk_count(&self) -> usize {
        unsafe { &*self.chunks.get() }.len()
    }
}

impl Drop for Arena {
    fn drop(&mut self) {
        // SAFETY: exclusive access, and tasks keep the arena alive while allocated.
        unsafe { self.trim() }
    }
}

fn chunk_layout() -> Layout {
    // SAFETY: non-zero size and a power of two alignment.
    unsafe { Layout::from_size_align_unchecked(CHUNK, ALIGN) }
}

fn global_alloc(layout: Layout) -> NonNull<u8> {
    // SAFETY: task layouts are never zero sized, and neither are chunks.
    NonNull::new(unsafe { alloc(layout) }).unwrap_or_else(|| handle_alloc_error(layout))
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn freed_blocks_are_reused_per_class() {
        let arena = Arena::new();
        let small = Layout::from_size_align(40, 8).unwrap();
        let large = Layout::from_size_align(200, 8).unwrap();
        unsafe {
            let a = arena.alloc(small);
            let b = arena.alloc(large);
            arena.free(a, small);
            arena.free(b, large);
            assert_eq!(arena.alloc(large), b);
            assert_eq!(arena.alloc(small), a);
        }
    }

    #[test]
    fn oversized_and_overaligned_layouts_use_the_global_allocator() {
        let arena = Arena::new();
        for layout in [
            Layout::from_size_align(MAX_BLOCK + 1, 8).unwrap(),
            Layout::from_size_align(64, 64).unwrap(),
        ] {
            unsafe {
                let ptr = arena.alloc(layout);
                assert_eq!(ptr.as_ptr() as usize % layout.align(), 0);
                arena.free(ptr, layout);
            }
        }
        assert!(unsafe { &*arena.chunks.get() }.is_empty());
    }

    #[test]
    #[cfg(not(target_family = "wasm"))]
    fn blocks_freed_on_other_threads_are_reused() {
        struct SendPtr(NonNull<u8>);
        // SAFETY: the test hands each block to exactly one thread.
        unsafe impl Send for SendPtr {}

        let arena = Arena::new();
        let layout = Layout::from_size_align(64, 16).unwrap();
        let mut blocks: Vec<_> = (0..1000).map(|_| unsafe { arena.alloc(layout) }).collect();
        let mut parts: Vec<Vec<SendPtr>> = blocks
            .chunks(250)
            .map(|part| part.iter().map(|&b| SendPtr(b)).collect())
            .collect();
        std::thread::scope(|scope| {
            for part in parts.drain(..) {
                let arena = &arena;
                scope.spawn(move || {
                    for block in part {
                        unsafe { arena.free(block.0, layout) };
                    }
                });
            }
        });
        let chunks = arena.chunk_count();
        let mut reused: Vec<_> = (0..1000).map(|_| unsafe { arena.alloc(layout) }).collect();
        reused.sort_unstable();
        blocks.sort_unstable();
        assert_eq!(reused, blocks);
        assert_eq!(arena.chunk_count(), chunks);
    }

    #[test]
    fn trim_releases_chunks() {
        let arena = Arena::new();
        let layout = Layout::from_size_align(64, 16).unwrap();
        unsafe {
            let block = arena.alloc(layout);
            arena.free(block, layout);
            arena.trim();
            assert!((*arena.chunks.get()).is_empty());
            let block = arena.alloc(layout);
            arena.free(block, layout);
        }
    }
}

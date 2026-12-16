// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::marker::PhantomPinned;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;
use std::task::Waker;

use qubit_io::AsyncCharOutput;
use qubit_io::AsyncOutput;

struct ItemOutput<'a, T> {
    items: &'a mut Vec<T>,
    pending: bool,
    _pinned: PhantomPinned,
}

impl<'a, T> ItemOutput<'a, T> {
    fn new(items: &'a mut Vec<T>) -> Self {
        Self {
            items,
            pending: true,
            _pinned: PhantomPinned,
        }
    }
}

impl<T: Copy> qubit_io::Output for ItemOutput<'_, T> {
    type Item = T;

    unsafe fn write_unchecked(&mut self, input: &[T], index: usize, count: usize) -> qubit_io::TransferResult<usize> {
        self.items.extend_from_slice(&input[index..index + count]);
        Ok(count)
    }

    fn flush(&mut self) -> qubit_io::TransferResult<()> {
        Ok(())
    }
}

impl<T: Copy> AsyncOutput for ItemOutput<'_, T> {
    type Item = T;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        input: &[T],
        index: usize,
        count: usize,
    ) -> Poll<qubit_io::TransferResult<usize>> {
        // SAFETY: No field is structurally pinned or moved out of this value.
        let this = unsafe { self.get_unchecked_mut() };
        if count == 0 {
            return Poll::Ready(Ok(0));
        }
        if this.pending {
            this.pending = false;
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        // SAFETY: The caller supplies a valid source range.
        Poll::Ready(unsafe { qubit_io::Output::write_unchecked(this, input, index, count) })
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<qubit_io::TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

fn write<O: AsyncCharOutput + ?Sized>(
    output: Pin<&mut O>,
    cx: &mut Context<'_>,
) -> Poll<qubit_io::TransferResult<usize>> {
    output.poll_write(cx, &['你', '🦀'])
}

#[test]
fn test_parameter_and_borrowed_opaque_return_preserve_pinned_pending_writes() {
    fn output(items: &mut Vec<char>) -> impl AsyncCharOutput + '_ {
        ItemOutput::new(items)
    }

    let mut items = Vec::new();
    {
        let mut output = std::pin::pin!(output(&mut items));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(
            write(output.as_mut(), &mut cx).is_pending(),
            "the first write poll should remain pending"
        );
        assert!(
            matches!(write(output.as_mut(), &mut cx), Poll::Ready(Ok(2))),
            "the second write poll should accept both characters"
        );
        assert!(
            matches!(output.as_mut().poll_flush(&mut cx), Poll::Ready(Ok(()))),
            "flushing should complete successfully"
        );
    }
    assert_eq!(items, ['你', '🦀']);
}

#[test]
fn test_unsized_base_trait_automatically_satisfies_specialized_bound() {
    let mut items = Vec::new();
    {
        let mut output = std::pin::pin!(ItemOutput::new(&mut items));
        let mut output: Pin<&mut dyn AsyncOutput<Item = char>> = output.as_mut();
        let mut cx = Context::from_waker(Waker::noop());
        assert!(
            write(output.as_mut(), &mut cx).is_pending(),
            "the first write poll should remain pending"
        );
        assert!(
            matches!(write(output.as_mut(), &mut cx), Poll::Ready(Ok(2))),
            "the second write poll should accept both characters"
        );
    }
    assert_eq!(items, ['你', '🦀']);
}

#[test]
fn test_specialized_trait_object_supports_pinned_writes() {
    let mut items = Vec::new();
    {
        let mut output: Pin<Box<dyn AsyncCharOutput + '_>> = Box::pin(ItemOutput::new(&mut items));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(
            write(output.as_mut(), &mut cx).is_pending(),
            "the first write poll should remain pending"
        );
        assert!(
            matches!(write(output.as_mut(), &mut cx), Poll::Ready(Ok(2))),
            "the second write poll should accept both characters"
        );
    }
    assert_eq!(items, ['你', '🦀']);
}

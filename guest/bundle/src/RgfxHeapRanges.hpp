/*
 * RgfxHeapRanges: where an Automatic heap places the resources made from it, as Metal's does.
 * The host makes the heap a Placement heap, and each resource goes to the offset picked here.
 *
 * Metal's Automatic heap, as measured (M3 Max, macOS 27, buffers placed by their gpuAddress):
 * - a resource takes its size exactly: a buffer its length, a texture its
 *   heapTextureSizeAndAlignWithDescriptor: size;
 * - it lies at the lowest offset, at its alignment, where that many bytes are free (first fit,
 *   not best fit): with holes of 5000 and 1000 bytes in that order, 800 bytes go in the first;
 * - the size goes back when the resource goes or is made aliasable, whichever comes first, and
 *   it joins the free bytes beside it;
 * - usedSize is the sum of the sizes taken; maxAvailableSizeWithAlignment: is the longest run of
 *   free bytes from an offset at that alignment (0 and 1 count as 1; Metal asserts for one that
 *   is not a power of two, and this answers 0);
 * - a size of 0 and a size no free run holds make nothing.
 *
 * Not thread-safe: RgfxHeap holds a lock around it. Header-only and free of Metal's headers, so
 * the tests build it as the bundle does. Our own code.
 */
#ifndef RGFX_HEAP_RANGES_HPP_
#define RGFX_HEAP_RANGES_HPP_

#include <stdint.h>

#include <iterator>
#include <map>
#include <utility>

class RgfxHeapRanges {
public:
	/// A heap of `size` bytes, every one free.
	explicit RgfxHeapRanges(uint64_t size)
	{
		if (size != 0)
			m_free[0] = size;
	}

	/// Takes `size` bytes at the lowest offset aligned to `align` (0 and 1 are any offset)
	/// where all of them are free, and answers it in `*offset`. False, taking nothing, for a
	/// size of 0, an alignment that is not a power of two, or where no free run holds them.
	bool take(uint64_t size, uint64_t align, uint64_t *offset)
	{
		if (size == 0 || !powerOfTwo(align))
			return false;
		for (auto it = m_free.begin(); it != m_free.end(); ++it) {
			const uint64_t start = it->first, end = it->first + it->second;
			uint64_t at = 0;
			if (!alignUp(start, align, &at) || at >= end || end - at < size)
				continue;
			// The run splits into what lies before the taken bytes and what lies after them.
			const uint64_t tail = at + size;
			if (at > start) {
				it->second = at - start;
				if (tail < end)
					m_free.emplace_hint(std::next(it), tail, end - tail);
			} else if (tail < end) {
				rekey(it, tail, end - tail);
			} else {
				m_free.erase(it);
			}
			m_used += size;
			*offset = at;
			return true;
		}
		return false;
	}

	/// Gives back the `size` bytes at `offset` that take() took, joined to the free bytes on
	/// either side.
	void give(uint64_t offset, uint64_t size)
	{
		if (size == 0)
			return;
		m_used -= size < m_used ? size : m_used;
		auto after = m_free.lower_bound(offset);
		const bool joinsAfter = after != m_free.end() && after->first == offset + size;
		if (after != m_free.begin()) {
			auto before = std::prev(after);
			if (before->first + before->second == offset) {
				before->second += size;
				if (joinsAfter) {
					before->second += after->second;
					m_free.erase(after);
				}
				return;
			}
		}
		if (joinsAfter)
			rekey(after, offset, size + after->second);
		else
			m_free.emplace_hint(after, offset, size);
	}

	/// The bytes taken and not given back.
	uint64_t used() const { return m_used; }

	/// The longest run of free bytes from an offset aligned to `align` (0 and 1 are any
	/// offset); 0 for an alignment that is not a power of two.
	uint64_t maxAvailable(uint64_t align) const
	{
		if (!powerOfTwo(align))
			return 0;
		uint64_t best = 0;
		for (const auto &run : m_free) {
			const uint64_t end = run.first + run.second;
			uint64_t at = 0;
			if (alignUp(run.first, align, &at) && at < end && end - at > best)
				best = end - at;
		}
		return best;
	}

private:
	// Move an interval endpoint, not its map allocation. The interval remains between
	// the same neighbors, so its old successor is the exact insertion hint.
	void rekey(std::map<uint64_t, uint64_t>::iterator it, uint64_t first, uint64_t length)
	{
		auto next = std::next(it);
		auto node = m_free.extract(it);
		node.key() = first;
		node.mapped() = length;
		m_free.insert(next, std::move(node));
	}

	static bool powerOfTwo(uint64_t align) { return (align & (align - 1)) == 0; }

	static bool alignUp(uint64_t v, uint64_t align, uint64_t *out)
	{
		if (align <= 1) {
			*out = v;
			return true;
		}
		if (__builtin_add_overflow(v, align - 1, out))
			return false;
		*out &= ~(align - 1);
		return true;
	}

	std::map<uint64_t, uint64_t> m_free; // the free runs: start -> length, none touching
	uint64_t m_used = 0;
};

#endif // RGFX_HEAP_RANGES_HPP_

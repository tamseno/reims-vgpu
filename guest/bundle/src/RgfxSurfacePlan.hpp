/*
 * Stable first-use ordering for an encoder's append-only surface lists.
 * Slots are indexes, never owning pointers or vector iterators.
 */
#ifndef RGFX_SURFACE_PLAN_HPP_
#define RGFX_SURFACE_PLAN_HPP_

#include <cstddef>
#include <cstdint>
#include <memory>
#include <utility>
#include <vector>

class RgfxSurfaceIndex {
public:
	// The caller owns the first count distinct entries. Catch up after an
	// append, so a failed append never leaves a pointer in the index.
	template <class At> bool contains(size_t count, const void *key, At at)
	{
		if (count < 16 || count >= (size_t(1) << 29)) {
			for (size_t i = 0; i < count; ++i) {
				if (at(i) == key)
					return true;
			}
			return false;
		}
		if (count > m_slots.size() / 2) {
			size_t capacity = 64;
			while (capacity / 2 < count)
				capacity *= 2;
			m_slots.assign(capacity, 0);
			m_indexed = 0;
		}
		const size_t mask = m_slots.size() - 1;
		while (m_indexed < count) {
			size_t slot = hash(at(m_indexed)) & mask;
			while (m_slots[slot] != 0)
				slot = (slot + 1) & mask;
			m_slots[slot] = static_cast<uint32_t>(++m_indexed);
		}
		for (size_t slot = hash(key) & mask; m_slots[slot]; slot = (slot + 1) & mask) {
			if (at(m_slots[slot] - 1) == key)
				return true;
		}
		return false;
	}

	void clear()
	{
		m_slots.clear();
		m_indexed = 0;
	}

private:
	static size_t hash(const void *key)
	{
		uint64_t h = static_cast<uint64_t>(reinterpret_cast<uintptr_t>(key));
		h ^= h >> 16;
		h *= 0x9e3779b97f4a7c15ull;
		return static_cast<size_t>(h ^ (h >> 32));
	}

	std::vector<uint32_t> m_slots;
	size_t m_indexed = 0;
};

// All parallel segments have joined. Only identity is settled here. CPU
// generations are still sampled at commit and writer slots at post.
// A write takes precedence over any number of reads of that same view.
// A removed reference always has another owner in one of the two prefixes.
inline void rgfxPlanSurfaces(std::vector<std::shared_ptr<void>> &writes,
                             std::vector<std::shared_ptr<void>> &uses)
{
	if ((writes.empty() && uses.size() < 2) || (uses.empty() && writes.size() < 2))
		return;
	RgfxSurfaceIndex seen;
	size_t nw = 0, nr = 0;
	auto at = [&](size_t i) { return i < nw ? writes[i].get() : uses[i - nw].get(); };
	for (size_t i = 0; i < writes.size(); ++i) {
		if (!seen.contains(nw, writes[i].get(), at)) {
			if (i != nw)
				writes[nw] = std::move(writes[i]);
			++nw;
		}
	}
	writes.resize(nw);
	for (size_t i = 0; i < uses.size(); ++i) {
		if (!seen.contains(nw + nr, uses[i].get(), at)) {
			if (i != nr)
				uses[nr] = std::move(uses[i]);
			++nr;
		}
	}
	uses.resize(nr);
}

#endif // RGFX_SURFACE_PLAN_HPP_

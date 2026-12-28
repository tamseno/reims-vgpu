// Native C++17 smoke and concurrency tests for the AIR caches. No Metal compiler.
// Build with RgfxAirArguments.cpp and the bundle src and graphics include paths.
// Pass the directory of the committed .metallibs, optionally a counted-locations AIR module.
#include "RgfxAirArguments.hpp"

#include <algorithm>
#include <atomic>
#include <cfenv>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <iterator>
#include <map>
#include <thread>

namespace {
using Bytes = std::vector<uint8_t>;
using Constants = std::vector<RgfxFunctionConstant>;
using Globals = std::map<uint64_t, int64_t>;

void require(bool ok, const char *what)
{
	if (!ok) {
		std::fprintf(stderr, "AIR cache check failed: %s\n", what);
		std::exit(1);
	}
}

Bytes load(const std::string &path)
{
	std::ifstream input(path, std::ios::binary);
	require(input.good(), "fixture open");
	Bytes bytes{std::istreambuf_iterator<char>(input), std::istreambuf_iterator<char>()};
	require(!bytes.empty() && !input.bad(), "fixture bytes");
	return bytes;
}

Bytes bitcode(const std::string &path, const char *entry)
{
	const auto bytes = load(path);
	const uint8_t *p = bytes.data(), *bc = nullptr;
	size_t n = bytes.size(), length = 0;
	rgfxMetallibAirSlice(p, n);
	require(rgfxMetallibBitcode(p, n, entry, &bc, &length) && bc != nullptr && length > 0,
	        "committed library entry");
	return Bytes(bc, bc + length);
}

RgfxFunctionConstant value(uint32_t index, uint32_t type, uint32_t bits)
{
	RgfxFunctionConstant c = {};
	c.index = index;
	c.data_type = type;
	std::memcpy(c.value, &bits, sizeof(bits));
	return c;
}

Globals evaluate(const RgfxAirEntries &m, const Constants &values)
{
	Globals out;
	require(rgfxAirConstantGlobals(m, values.data(), static_cast<uint32_t>(values.size()), out),
	        "integer globals available");
	return out;
}

void exercise(const Bytes &bytes, bool counted)
{
	RgfxAirModuleCache modules(16u << 20);
	const auto plain = modules.moduleOf(bytes.data(), bytes.size(), false);
	const auto full = modules.moduleOf(bytes.data(), bytes.size());
	require(plain != full && !plain->entriesRead && full->entriesRead && full->entries.code != nullptr,
	        "plain and full reads remain distinct");
	const Bytes reopened = bytes;
	auto same = modules.moduleOf(reopened.data(), reopened.size());
	require(same == full && modules.reads() == 2, "same bytes from another library");
	require(modules.moduleOf(bytes.data(), bytes.size(), false) == plain, "plain read survives");
	Bytes otherBytes = bytes;
	otherBytes[0] ^= 1;
	auto other = modules.moduleOf(otherBytes.data(), otherBytes.size());
	require(other != full && !other->entriesRead, "same-length different bytes do not alias");

	const auto &m = full->entries;
	Constants a = {value(0, 29, 3)};
	if (counted) {
		a.push_back(value(1, 29, 2));
		a.push_back(value(2, 53, 1));
	}
	Constants b = a;
	b[0] = value(0, 29, 5);
	const uint64_t initial = rgfxAirInitialisersRun();
	Globals first = evaluate(m, a);
	require(rgfxAirInitialisersRun() == initial + 1, "fresh module runs its initialisers");
	const auto hits = rgfxAirLocationHits();
	const Globals reference = first;
	first[UINT64_MAX] = -1;
	require(evaluate(same->entries, a) == reference && rgfxAirLocationHits() == hits + 1,
	        "same constants reuse an independent result");
	const Globals changed = evaluate(m, b);
	require(rgfxAirInitialisersRun() == initial + 2 && evaluate(m, a) == reference,
	        "different constant payload misses, prior value remains valid");
	if (counted) {
		auto has = [](const Globals &g, int64_t v) {
			return std::any_of(g.begin(), g.end(), [v](const auto &pair) { return pair.second == v; });
		};
		require(reference != changed && has(reference, 11) && has(changed, 13),
		        "first + 8 is recomputed per value");
	}
	const uint64_t before = rgfxAirInitialisersRun();
	auto differentType = a, differentIndex = a, differentTail = a;
	differentType.front().data_type = 33;
	differentIndex.front().index = 42;
	differentTail.front().value[sizeof(differentTail.front().value) - 1] = 1;
	evaluate(m, differentType);
	evaluate(m, differentIndex);
	evaluate(m, differentTail);
	evaluate(m, {});
	require(rgfxAirInitialisersRun() == before + 4, "type, index, last byte and count are keyed");
	RgfxAirEntries independent;
	require(rgfxReadAirEntries(bytes.data(), bytes.size(), independent) && independent.code != m.code,
	        "independent module owner");
	require(evaluate(independent, a) == reference && rgfxAirInitialisersRun() == before + 5,
	        "same function name in another read has a separate key");
	const int rounding = std::fegetround();
	if (rounding == FE_TONEAREST && std::fesetround(FE_DOWNWARD) == 0) {
		const auto previous = rgfxAirInitialisersRun();
		evaluate(m, a);
		require(rgfxAirInitialisersRun() == previous + 1, "rounding environment does not cross hits");
		require(std::fesetround(rounding) == 0, "restore test thread rounding");
	}
	std::atomic<bool> ok{true};
	std::vector<std::thread> readers;
	for (unsigned i = 0; i < 8; ++i) {
		readers.emplace_back([&, i] {
			for (unsigned j = 0; j < 128; ++j) {
				auto held = modules.moduleOf(bytes.data(), bytes.size());
				const bool swap = ((i + j) & 1u) != 0;
				if (held != full || evaluate(held->entries, swap ? b : a) != (swap ? changed : reference))
					ok.store(false);
				if (i == 0) {
					auto fresh = a;
					fresh.front() = value(0, 29, 100 + j);
					evaluate(m, fresh);
				}
			}
		});
	}
	for (auto &worker : readers)
		worker.join();
	require(ok.load(), "concurrent eviction and alternating values");
	const auto old = rgfxAirInitialisersRun();
	Constants oversized(129, value(0, 29, 3));
	evaluate(m, oversized);
	evaluate(m, oversized);
	require(rgfxAirInitialisersRun() == old + 2, "oversized keys take the original path");
}
} // namespace

int main(int argc, char **argv)
{
	require(argc == 2 || argc == 3, "pass tests/shaders and optionally the counted-locations .air");
	const std::string root = argv[1];
	const auto fc = bitcode(root + "/fc.metallib", "fc_kernel");
	const auto add = bitcode(root + "/compute_add.metallib", "add_one");
	exercise(fc, false);
	RgfxAirModuleCache libs(16u << 20);
	const auto lhs = libs.moduleOf(fc.data(), fc.size());
	const auto rhs = libs.moduleOf(add.data(), add.size());
	require(lhs != rhs && rhs->entriesRead && !rhs->entries.code, "different committed library");
	Globals none{{1, 1}};
	require(!rgfxAirConstantGlobals(rhs->entries, nullptr, 0, none) && none.empty(),
	        "constant-free library cannot inherit prior globals");
	if (argc == 3)
		exercise(load(argv[2]), true);
	std::printf("AIR cache checks passed, initialisers %llu, hits %llu\n",
	            static_cast<unsigned long long>(rgfxAirInitialisersRun()),
	            static_cast<unsigned long long>(rgfxAirLocationHits()));
	return 0;
}

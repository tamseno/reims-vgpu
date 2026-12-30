// Bounded, read-only load from a private synthetic file, controlled by a pipe.
// All I/O policy changes apply only to the temporary reader's own thread.
#include <algorithm>
#include <atomic>
#include <cerrno>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <poll.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <thread>
#include <unistd.h>
#include <vector>

constexpr int length=4096, pages=2048;
static const char *file="pressure-v2.bin";
static uint64_t stamp(){ return clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW); }

static int stage() {
    int fd=open(file,O_CREAT|O_WRONLY|O_EXCL|O_NOFOLLOW,0600);
    if(fd < 0 || fcntl(fd,F_NOCACHE,1)) return 4;
    uint64_t data[length/8];
    uint64_t state=0x123456;
    for(int i=0;i<pages;++i) {
        for(auto &v:data) {
            state^=state<<13; state^=state>>7; state^=state<<17; v=state;
        }
        data[0]=i;
        if(write(fd,data,length)!=length) return 5;
    }
    if(fcntl(fd,F_FULLFSYNC,0)||close(fd))return 6;
    return 0;
}

static int reader() {
    int fd=open(file,O_RDONLY|O_NOFOLLOW);
    struct stat info;
    if(fd<0 || fstat(fd,&info) || !S_ISREG(info.st_mode) ||
       info.st_uid!=getuid() || info.st_size!=pages*length ||
       fcntl(fd,F_NOCACHE,1) || fcntl(fd,F_RDAHEAD,0)) return -1;
    return fd;
}

static uint64_t result(std::vector<uint64_t>& values,unsigned pct) {
    if(values.empty())return 0;
    std::sort(values.begin(),values.end());
    return values[(values.size()*pct+99)/100-1]/1000;
}

int main(int argc, char **argv) {
    if (access(".load-guard",F_OK) || getuid()==0 || argc<2) return 2;
    if (!strcmp(argv[1],"stage")) return stage();
    if(argc!=6) return 3;
    const int rate=atoi(argv[1]),policy=atoi(argv[2]),lanes=atoi(argv[3]);
    const int tier=!strcmp(argv[4],"utility") ? IOPOL_UTILITY : IOPOL_THROTTLE;
    const bool paced=!strcmp(argv[5],"paced");
    if(rate<0 || rate>6000 || policy<0 || policy>2 || lanes<0 || lanes>16) return 7;
    int fd=reader();
    if(fd<0)return 8;
    std::atomic<bool> finished{false},error{false};
    std::vector<std::vector<uint64_t>> samples(lanes);
    std::vector<uint64_t> fast;
    std::atomic<int> active{0};
    const auto start=stamp();
    std::vector<std::thread> monitors;
    for (int lane=0;lane<lanes;++lane) monitors.emplace_back([&,lane](){
        int bg=reader();
        if(bg<0||setiopolicy_np(IOPOL_TYPE_DISK,IOPOL_SCOPE_THREAD,tier)){
            error=true;return;
        }
        alignas(length) uint64_t data[length/8];
        ++active;
        unsigned page=lane*53;
        auto due=start+lane*40000000ULL;
        while(!finished.load() && stamp()-start<20000000000ULL) {
            if(paced) {
                if(stamp()<due){usleep(10000);continue;}
                due+=480000000ULL;
            }
            page=(page+113)%pages;
            auto t=stamp();
            if(pread(bg,data,length,page*length)!=length || data[0]!=page) {
                error=true;break;
            }
            samples[lane].push_back(stamp()-t);
            usleep(12000);
        }
        close(bg);
    });
    if(policy && setiopolicy_np(IOPOL_TYPE_DISK,IOPOL_SCOPE_THREAD,
            policy==1 ? IOPOL_PASSIVE : IOPOL_THROTTLE)) error=true;
    while(active.load()<lanes && !error.load() && stamp()-start<1000000000ULL) usleep(100);
    if(active.load()!=lanes)error=true;
    bool requested=false;
    puts("ready");
    fflush(stdout);
    pollfd input{0,POLLIN,0};
    alignas(length) uint64_t data[length/8];
    int page=57;
    while(!error.load() && stamp()-start < 20000000000ULL) {
        int stop=poll(&input,1,rate ? 0 : 20);
        if(stop<0 && errno==EINTR)continue;
        if(stop!=0) {
            requested=stop>0 && (input.revents&(POLLIN|POLLHUP));
            break;
        }
        if(!rate)continue;
        auto t=stamp();
        if(paced) {
            auto due=start+fast.size()*(1000000000ULL/rate);
            if(t<due){usleep((uint32_t)((due-t)/1000));continue;}
        }
        page=(page+331)%pages;
        if(pread(fd,data,length,page*length)!=length||data[0]!=(uint64_t)page) {
            error=true;break;
        }
        fast.push_back(stamp()-t);
        auto target=t+1000000000ULL/rate;
        auto end=stamp();
        if(!paced && target>end+50000)usleep((uint32_t)((target-end)/1000));
    }
    const double seconds=(stamp()-start)/1e9;
    finished=true;
    for(auto &monitor:monitors) monitor.join();
    close(fd);
    if(error.load() || !requested || seconds>=20.0)return 10;
    std::vector<uint64_t> slow;
    for(const auto &v:samples) slow.insert(slow.end(),v.begin(),v.end());
    printf("{\"seconds\":%.6f,\"per_lane\":[",seconds);
    for(int i=0;i<lanes;i++)printf("%s%zu",i?",":"",samples[i].size());
    printf("],\"count\":%zu,\"iops\":%.2f,\"p50_us\":%llu,\"p95_us\":%llu,"
           "\"probe_count\":%zu,\"probe_p50_us\":%llu,\"probe_p95_us\":%llu}\n",
           fast.size(),fast.size()/seconds,result(fast,50),result(fast,95),
           slow.size(),result(slow,50),result(slow,95));
    return 0;
}

// Local ImageIO replay. All resources are procedural test data, stored only
// in the throwaway directory. Reads bypass the guest's file data cache.
#import <Foundation/Foundation.h>
#import <ImageIO/ImageIO.h>
#import <CommonCrypto/CommonDigest.h>
#include <algorithm>
#include <atomic>
#include <fcntl.h>
#include <libproc.h>
#include <string>
#include <sys/resource.h>
#include <sys/stat.h>
#include <thread>
#include <vector>
#include <unistd.h>
#include <time.h>

constexpr int cards=18, side=640, output=260;
static double now(){return clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW)/1e6;}
static auto path(int i){return "frames.noindex/card-"+std::to_string(i)+".jpeg";}
static void fail(const char* op){fprintf(stderr,"probe: %s\n",op);exit(4);}

static unsigned bits(unsigned &seed){
    seed^=seed<<13; seed^=seed>>17; seed^=seed<<5;
    return seed;
}

static void stage(CGColorSpaceRef cs) {
    if(mkdir("frames.noindex",0700))fail("stage folder");
    unsigned seed=71298;
    for(int i=0;i<cards;i++)@autoreleasepool {
        std::vector<uint8_t> pixels(side*side*4);
        for(int y=0;y<side;y++)for(int x=0;x<side;x++){
            auto *p=&pixels[4*(y*side+x)];
            int noise=bits(seed)%48;
            p[0]=((x+y*3+i*9)%200+noise);
            p[1]=(((x*x+y*y)/(56+i)+16*i)%210+noise/2);
            p[2]=(((x^y)+(i+1)*29)%210+noise/2);
            p[3]=255;
        }
        auto context=CGBitmapContextCreate(pixels.data(),side,side,8,side*4,
                                             cs,kCGImageAlphaNoneSkipLast);
        if(!context)fail("context");
        auto img=CGBitmapContextCreateImage(context);
        CGContextRelease(context);
        if(!img)fail("source image");
        auto bytes=[NSMutableData data];
        auto dest=CGImageDestinationCreateWithData((__bridge CFMutableDataRef)bytes,CFSTR("public.jpeg"),1,nil);
        if(!dest)fail("encoder");
        NSDictionary *options=@{(__bridge NSString*)kCGImageDestinationLossyCompressionQuality:@0.82};
        CGImageDestinationAddImage(dest,img,(__bridge CFDictionaryRef)options);
        if(!CGImageDestinationFinalize(dest))fail("encode");
        CFRelease(dest);
        CGImageRelease(img);
        int fd=open(path(i).c_str(),O_CREAT|O_WRONLY|O_EXCL|O_NOFOLLOW,0600);
        if(fd<0 || fcntl(fd,F_NOCACHE,1) ||
           write(fd,bytes.bytes,bytes.length)!=(ssize_t)bytes.length ||
           fsync(fd) || close(fd))fail("write");
    }
}

static uint64_t diskBytes() {
    struct rusage_info_v2 usage{};
    if(proc_pid_rusage(getpid(),RUSAGE_INFO_V2,reinterpret_cast<rusage_info_t *>(&usage))!=0)
        fail("process read counter");
    return usage.ri_diskio_bytesread;
}

struct Tile {
    std::vector<uint8_t> rgba;
    double start{},loaded{},done{};
    size_t length{};
};

static void render(Tile& tile, int i, CGColorSpaceRef cs) {
    tile.start=now();
    int fd=open(path(i).c_str(),O_RDONLY|O_NOFOLLOW);
    struct stat st;
    if(fd<0 || fstat(fd,&st) || !S_ISREG(st.st_mode) || st.st_uid!=getuid() ||
       st.st_size<=0 || st.st_size>2*1024*1024 || fcntl(fd,F_NOCACHE,1) ||
       fcntl(fd,F_RDAHEAD,0)) fail("open data");
    tile.length=st.st_size;
    auto bytes=[NSMutableData dataWithLength:tile.length];
    if(pread(fd,bytes.mutableBytes,tile.length,0)!=st.st_size || close(fd))fail("read");
    tile.loaded=now();
    auto src=CGImageSourceCreateWithData((__bridge CFDataRef)bytes,nil);
    if(!src)fail("decoder");
    NSDictionary *opts=@{(__bridge NSString*)kCGImageSourceCreateThumbnailFromImageAlways:@YES,
                         (__bridge NSString*)kCGImageSourceThumbnailMaxPixelSize:@(output),
                         (__bridge NSString*)kCGImageSourceShouldCacheImmediately:@YES};
    auto img=CGImageSourceCreateThumbnailAtIndex(src,0,(__bridge CFDictionaryRef)opts);
    if(!img || CGImageGetWidth(img)!=output || CGImageGetHeight(img)!=output)fail("thumbnail");
    auto ctx=CGBitmapContextCreate(tile.rgba.data(),output,output,8,output*4,cs,kCGImageAlphaPremultipliedLast);
    if(!ctx)fail("canvas");
    CGContextDrawImage(ctx,CGRectMake(0,0,output,output),img);
    CGContextFlush(ctx);
    CGContextRelease(ctx);
    CGImageRelease(img);
    CFRelease(src);
    tile.done=now();
}

int main(int argc,char**argv){
    @autoreleasepool {
        if(getuid()==0 || access(".load-guard",F_OK) || argc!=2)return 2;
        CGColorSpaceRef cs=CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        if(!cs)return 3;
        if(!strcmp(argv[1],"stage")){
            stage(cs);
            CGColorSpaceRelease(cs);
            return 0;
        }
        bool background=!strcmp(argv[1],"utility");
        if(!background && strcmp(argv[1],"normal"))return 5;
        std::atomic<int> next{0};
        std::vector<Tile> frames(cards);
        for(auto &tile:frames)tile.rgba.resize(output*output*4);
        std::vector<std::thread> workers;
        const auto baseline=diskBytes();
        double zero=now();
        for(int i=0;i<4;i++)workers.emplace_back([&]{
            if(background && setiopolicy_np(IOPOL_TYPE_DISK,IOPOL_SCOPE_THREAD,IOPOL_UTILITY))
                fail("cannot set test thread I/O class");
            for(int j=next++;j<cards;j=next++)@autoreleasepool{render(frames[j],j,cs);}
        });
        for(auto &worker:workers)worker.join();
        CGColorSpaceRelease(cs);
        printf("{\"disk_bytes\":%llu,\"tiles\":[",diskBytes()-baseline);
        for(int j=0;j<cards;j++){
            auto &t=frames[j];
            unsigned char hash[CC_SHA256_DIGEST_LENGTH];
            CC_SHA256(t.rgba.data(),(CC_LONG)t.rgba.size(),hash);
            printf("%s[%.3f,%.3f,%.3f,%zu,\"",j?",":"",t.start-zero,t.loaded-zero,t.done-zero,t.length);
            for(auto b:hash)printf("%02x",b);
            printf("\"]");
        }
        puts("]}");
    }
    return 0;
}

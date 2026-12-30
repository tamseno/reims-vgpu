// One-shot pixel verifier. The benchmark owns all the drawing buffers.
// Hashes and stdout writes run only after the last draw has completed.
#import <AppKit/AppKit.h>
#import <CommonCrypto/CommonDigest.h>
#include <atomic>
#include <vector>
#include <dlfcn.h>

@interface NSObject(GridServices)
- (instancetype)initWithBundleURL:(NSURL *)url;
- (instancetype)initWithSize:(CGSize)size scale:(CGFloat)scale;
- (void)setBackgroundStyle:(NSInteger)style;
- (void)applyIconAppearanceConfiguration:(id)configuration;
- (id)currentIconAppearanceConfiguration;
- (id)prepareImageForDescriptor:(id)descriptor;
- (CGImageRef)CGImageForImageDescriptor:(id)descriptor;
@end

static double nowMs() {
    return clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW) / 1e6;
}

struct Slot {
    double started, acquired, prepared, drawn;
    bool ok;
};

static void workspaceIcon(NSString *path, CGContextRef context, int size, double scale, Slot &s) {
    NSGraphicsContext *saved = NSGraphicsContext.currentContext;
    NSGraphicsContext.currentContext =
        [NSGraphicsContext graphicsContextWithCGContext:context flipped:NO];
    NSImage *image = [NSWorkspace.sharedWorkspace iconForFile:path];
    s.acquired = s.prepared = nowMs();
    CGContextScaleCTM(context, scale, scale);
    [image drawInRect:NSMakeRect(0,0,size/scale,size/scale)
             fromRect:NSZeroRect operation:NSCompositingOperationCopy fraction:1];
    CGContextFlush(context);
    NSGraphicsContext.currentContext = saved;
    s.ok = image != nil;
}

static void fileIcon(NSString *path, CGContextRef context, int size,
                     Class cls, id descriptor, Slot &s) {
    NSURL *ref = [NSURL fileURLWithPath:path isDirectory:YES].fileReferenceURL;
    if (!ref) return;
    id icon = [[cls alloc] initWithBundleURL:ref];
    s.acquired = nowMs();
    if (![icon prepareImageForDescriptor:descriptor]) return;
    s.prepared = nowMs();
    CGImageRef image = [icon CGImageForImageDescriptor:descriptor];
    if (!image) return;
    CGContextDrawImage(context, CGRectMake(0,0,size,size), image);
    CGContextFlush(context);
    s.ok = true;
}

int main(int argc, char **argv) {
    @autoreleasepool {
        if (argc != 4) return 2;
        const int lanes = atoi(argv[1]), size = atoi(argv[2]);
        const bool files = !strcmp(argv[3], "finder");
        if ((!files && strcmp(argv[3], "workspace")) || lanes < 1 || lanes > 12 ||
            size < 32 || size > 256) return 3;
        NSData *input = [NSFileHandle.fileHandleWithStandardInput readDataToEndOfFile];
        NSArray *paths = [NSJSONSerialization JSONObjectWithData:input options:0 error:NULL];
        if (![paths isKindOfClass:NSArray.class] || paths.count < 2 || paths.count > 128) return 4;
        const int count = (int)paths.count;
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyProhibited];
        const double scale = NSScreen.mainScreen.backingScaleFactor;
        if (scale != 1 && scale != 2) return 5;
        NSWorkspace *workspace = NSWorkspace.sharedWorkspace;
        Class iconClass = Nil;
        NSMutableArray *descriptors = [NSMutableArray array];
        if (files) {
            if (NSProcessInfo.processInfo.operatingSystemVersion.majorVersion != 26 ||
                !dlopen("/System/Library/PrivateFrameworks/IconServices.framework/IconServices",
                        RTLD_LOCAL|RTLD_LAZY)) return 6;
            iconClass = NSClassFromString(@"ISBundleIcon");
            Class desc = NSClassFromString(@"ISImageDescriptor");
            if (![iconClass instancesRespondToSelector:@selector(initWithBundleURL:)] ||
                ![iconClass instancesRespondToSelector:@selector(prepareImageForDescriptor:)] ||
                ![iconClass instancesRespondToSelector:@selector(CGImageForImageDescriptor:)] ||
                ![desc instancesRespondToSelector:@selector(initWithSize:scale:)] ||
                ![desc instancesRespondToSelector:@selector(setBackgroundStyle:)] ||
                ![desc instancesRespondToSelector:@selector(applyIconAppearanceConfiguration:)] ||
                ![workspace respondsToSelector:@selector(currentIconAppearanceConfiguration)]) return 7;
            for (int i = 0; i < lanes; ++i) {
                id d = [[desc alloc] initWithSize:CGSizeMake(64,64) scale:scale];
                [d setBackgroundStyle:NSBackgroundStyleEmphasized];
                [d applyIconAppearanceConfiguration:[workspace currentIconAppearanceConfiguration]];
                if (!d) return 8;
                [descriptors addObject:d];
            }
        }
        const size_t stride = (size_t)size * size * 4;
        std::vector<unsigned char> all(stride * count);
        std::vector<Slot> times(count);
        auto *data = all.data();
        auto *slots = times.data();
        std::atomic<int> cursor{0};
        auto *index = &cursor;
        CGColorSpaceRef cs = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        if (!cs) return 9;
        const double start = nowMs();
        dispatch_apply(lanes, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED,0), ^(size_t lane) {
            for (int j = (*index)++; j < count; j = (*index)++) {
                @autoreleasepool {
                    Slot &s = slots[j];
                    s.started = nowMs();
                    auto ctx = CGBitmapContextCreate(data + stride*j, size, size, 8, size*4,
                                                     cs, kCGImageAlphaPremultipliedLast);
                    if (!ctx) continue;
                    if (files) fileIcon(paths[j],ctx,size,iconClass,descriptors[lane],s);
                    else workspaceIcon(paths[j],ctx,size,scale,s);
                    CGContextRelease(ctx);
                    s.drawn = nowMs();
                }
            }
        });
        const double done = nowMs();
        CGColorSpaceRelease(cs);
        if (getenv("GRID_SAMPLE")) {
            for (auto &s : times) if (!s.ok) return 10;
            if (fwrite(data,1,all.size(),stdout) != all.size()) return 11;
            return 0;
        }
        printf("{\"group\":%.3f,\"scale\":%.0f,\"items\":[", done-start, scale);
        for (int i = 0; i < count; ++i) {
            auto &s = times[i];
            if (!s.ok) return 10;
            const unsigned char *p = data + stride*i;
            unsigned char hash[CC_SHA256_DIGEST_LENGTH];
            CC_SHA256(p, (CC_LONG)stride, hash);
            size_t nonzero = 0;
            for (size_t j = 3; j < stride; j += 4) if (p[j]) ++nonzero;
            printf("%s[%.3f,%.3f,%.3f,%.3f,%zu,\"",i ? "," : "",s.started-start,
                   s.acquired-start,s.prepared-start,s.drawn-start,nonzero);
            for (auto b : hash) printf("%02x",b);
            printf("\"]");
        }
        puts("]}");
        return 0;
    }
}

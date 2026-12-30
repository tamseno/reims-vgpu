// 4K compositor workload. Public AppKit and QuartzCore, all artwork generated locally.
#import <AppKit/AppKit.h>
#import <QuartzCore/QuartzCore.h>
#import <Metal/Metal.h>
#import <mach/mach_time.h>
#include <array>
#include <algorithm>
#include <cmath>
#include <cstdio>
#include <vector>
#include <sys/resource.h>
#include <time.h>

static uint64_t ns() { return clock_gettime_nsec_np(CLOCK_UPTIME_RAW); }
static double usedMs() {
    struct rusage u = {};
    getrusage(RUSAGE_SELF, &u);
    return 1000.0 * (u.ru_utime.tv_sec + u.ru_stime.tv_sec) +
        .001 * (u.ru_utime.tv_usec + u.ru_stime.tv_usec);
}
static void line(NSDictionary *values) {
    NSData *data = [NSJSONSerialization dataWithJSONObject:values options:0 error:nullptr];
    if (!data) exit(90);
    fwrite(data.bytes, 1, data.length, stdout);
    putchar('\n');
    fflush(stdout);
}
static NSColor *rgb(unsigned hex, double alpha = 1) {
    return [NSColor colorWithSRGBRed:((hex >> 16) & 255) / 255.0
                               green:((hex >> 8) & 255) / 255.0
                                blue:(hex & 255) / 255.0 alpha:alpha];
}
static constexpr unsigned palette[][3] = {
    {0x09152D,0x3363FA,0x82FAEB}, {0x320E2D,0xE35754,0xFFDE7A},
    {0x1A0B34,0x7544D7,0xFEB1DE}, {0x0A2824,0x098F79,0xDEED90},
    {0x301F49,0xC695E9,0xFBF3D6}, {0x081E2C,0x1478BF,0xC4F6F5},
    {0x221442,0xDF3F73,0xFFB399}, {0x322422,0xCA7540,0xF9E8AA}
};
static CGImageRef artwork(unsigned seed) {
    CGColorSpaceRef space=CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    CGContextRef c=CGBitmapContextCreate(nullptr,448,448,8,448*4,space,
        kCGImageAlphaPremultipliedLast | (CGBitmapInfo)kCGBitmapByteOrder32Big);
    if (!c) exit(91);
    const unsigned *p=palette[(seed*5+seed/8)%8];
    NSArray *colors=@[(__bridge id)rgb(p[0]).CGColor,(__bridge id)rgb(p[1]).CGColor,
        (__bridge id)rgb(p[2]).CGColor];
    CGFloat stops[]={0,.62,1};
    CGGradientRef g=CGGradientCreateWithColors(space,(__bridge CFArrayRef)colors,stops);
    CGContextDrawLinearGradient(c,g,CGPointMake(12,448),CGPointMake(401,-10),
        kCGGradientDrawsBeforeStartLocation | kCGGradientDrawsAfterEndLocation);
    CGContextSaveGState(c);
    CGContextTranslateCTM(c,219+38*sin(seed),224+28*cos(seed*.71));
    CGContextRotateCTM(c,.53*seed);
    CGContextSetBlendMode(c,kCGBlendModeScreen);
    CGRect solar=CGRectMake(-113,-113,226,226);
    CGContextSetFillColorWithColor(c,rgb(p[2],.71).CGColor);
    CGContextFillEllipseInRect(c,solar);
    CGContextSetLineCap(c,kCGLineCapRound);
    for(int k=0;k<54;k++) {
        double t=k/53.;
        CGContextSetStrokeColorWithColor(c,rgb(0xFFFFFF,.26+.38*t).CGColor);
        CGContextSetLineWidth(c,k%10?1.35:3.1);
        auto r=42+t*220.;
        CGContextStrokeEllipseInRect(c,CGRectMake(-r,-r*(.30+.5*t),2*r,r*(.60+t)));
        CGContextRotateCTM(c,.015*(1+seed%4));
    }
    CGContextRestoreGState(c);
    for(int k=0;k<19;k++) {
        double y=95-k*8.2;
        CGContextMoveToPoint(c,-4,-1);
        CGContextAddLineToPoint(c,-4,y+44);
        CGContextAddCurveToPoint(c,115,285-6*k,311,-46+sin(.53*seed)*72+k,458,159-k*5.1);
        CGContextAddLineToPoint(c,458,-1);
        CGContextClosePath(c);
        CGContextSetFillColorWithColor(c,rgb(p[0],.22).CGColor);
        CGContextSetStrokeColorWithColor(c,rgb(p[2],.70).CGColor);
        CGContextSetLineWidth(c,1.25);
        CGContextDrawPath(c,kCGPathFillStroke);
    }
    for(unsigned k=0;k<93;k++){
        double x=12+fmod(k*137.29+19*seed,424.),y=14+fmod(71.93*k+42*seed,420.);
        double d=k%9==0?4.5:1.4;
        CGContextSetFillColorWithColor(c,rgb(0xffffff,k%9==0?.88:.43).CGColor);
        CGContextFillEllipseInRect(c,CGRectMake(x,y,d,d));
    }
    CGImageRef im=CGBitmapContextCreateImage(c);
    CGGradientRelease(g);CGContextRelease(c);CGColorSpaceRelease(space);
    return im;
}
static CALayer *panel(CALayer *root, CGRect bounds) {
    CALayer *x=[CALayer layer];x.bounds=bounds;x.contentsScale=2;
    x.allowsEdgeAntialiasing=YES;
    [root addSublayer:x];return x;
}
static NSTextField *type(NSView *v, NSString *s, CGFloat size, NSRect r, double weight) {
    NSTextField *label=[NSTextField labelWithString:s];
    label.font=[NSFont systemFontOfSize:size weight:weight];
    label.textColor=NSColor.whiteColor;label.alignment=NSTextAlignmentCenter;
    label.frame=r;[v addSubview:label];return label;
}
struct Sample { uint64_t time;uint32_t cost;int32_t lead; };
static constexpr int perPlane=55;
static std::array<Sample,20000> samples;
static int tiers[20];static unsigned countTier;
static uint64_t span, settle;
static double refresh;
static unsigned hold = 0;
static bool stopped=false;
static bool proof=false;
static int proofMask;
static int layouts[20];
@interface Orbit : NSObject {
    NSWindow *win;
    NSView *field;
    CAGradientLayer *sky;
    CALayer *world;
    NSMutableArray<CALayer *> *tiles,*halos,*glints;
    NSMutableArray<NSGlassEffectView *> *glass;
    NSMutableArray *art;
    CADisplayLink *source;
    uint64_t stepStart,measureStart;
    double cpu0;
    unsigned segment,n;
    int depth;
}
- (void)start;
- (void)stop;
- (int)throughput:(int)cards frames:(int)frames depth:(int)inFlight preview:(bool)preview;
@end
@implementation Orbit
- (void)build:(int)level {
    [CATransaction begin]; [CATransaction setDisableActions:YES];
    if(proof)proofMask=layouts[segment];
    sky.hidden=(proofMask&1)!=0;
    // A tilted card can cross z=0. The gradient is a backdrop, so keep it
    // behind even the back edge, including while the layers are moving.
    // Only the explicit diagnostic may place it in the intersecting plane.
    sky.zPosition=(proofMask&128)?0:-800;
    for(CALayer *t in tiles)[t removeFromSuperlayer];
    for(NSView *v in glass)[v removeFromSuperview];
    tiles=[NSMutableArray new];glints=[NSMutableArray new];halos=[NSMutableArray new];
    glass=[NSMutableArray new];depth=level;
    const int cards=level;
    for(int j=0;j<cards;j++){
        const int index=cards-j-1;
        CALayer *card=panel(world,CGRectMake(0,0,221,221));
        if(proofMask&32)card.allowsGroupOpacity=NO;
        if(proofMask&512){card.shouldRasterize=YES;card.rasterizationScale=2;}
        if(proofMask&1024)card.allowsEdgeAntialiasing=NO;
        if(proofMask&2048)card.zPosition=500+index;
        card.shadowOpacity=.56;card.shadowOffset=CGSizeMake(0,-11);
        if(proofMask&8)card.shadowOpacity=0;
        card.shadowRadius=14;
        CGPathRef path=CGPathCreateWithRoundedRect(card.bounds,24,24,nullptr);
        card.shadowPath=path;CGPathRelease(path);
        CALayer *image=panel(card,card.bounds);
        image.position=CGPointMake(110.5,110.5);
        image.contents=art[(index*7+index/11)%art.count];
        image.cornerRadius=24;image.cornerCurve=kCACornerCurveContinuous;
        image.masksToBounds=YES;
        image.borderColor=rgb(0xffffff,.31).CGColor;image.borderWidth=.8;
        CALayer *ring=panel(image,CGRectMake(0,0,123,123));
        ring.borderColor=rgb(0xfff2e1,.68).CGColor;ring.borderWidth=.85;
        ring.cornerRadius=61.5;ring.position=CGPointMake(110,118);
        ring.backgroundColor=rgb(0x222449,.12).CGColor;
        CALayer *sat=panel(ring,CGRectMake(0,0,11,11));
        sat.position=CGPointMake(61.5,123);sat.cornerRadius=5.5;
        sat.backgroundColor=rgb(0xffffff,.93).CGColor;
        CAGradientLayer *sheen=[CAGradientLayer layer];
        sheen.bounds=CGRectMake(0,0,150,340);
        sheen.colors=@[(__bridge id)rgb(0xffffff,0).CGColor,
            (__bridge id)rgb(0xffffff,.29).CGColor,(__bridge id)rgb(0xffffff,0).CGColor];
        sheen.startPoint=CGPointMake(0,.5);sheen.endPoint=CGPointMake(1,.5);
        sheen.transform=CATransform3DMakeRotation(.37,0,0,1);
        [image addSublayer:sheen];
        if(proofMask&64){image.masksToBounds=NO;sheen.hidden=YES;ring.hidden=YES;}
        [tiles addObject:card];[halos addObject:ring];[glints addObject:sheen];
    }
    if(!win){[CATransaction commit];return;}
    int lenses=4+(cards-perPlane)*2/perPlane;
    for(int i=0;i<lenses;i++){
        double size=102+((i*37)%98);
        NSGlassEffectView *view=[[NSGlassEffectView alloc]initWithFrame:NSMakeRect(0,0,size,size)];
        view.style=NSGlassEffectViewStyleClear;
        view.cornerRadius=size*.5;view.wantsLayer=YES;
        [field.superview addSubview:view];
        [glass addObject:view];
    }
    NSGlassEffectView *badge=[[NSGlassEffectView alloc]initWithFrame:NSMakeRect(705,459,510,162)];
    badge.wantsLayer=YES;badge.cornerRadius=49;
    NSView *labels=[[NSView alloc]initWithFrame:badge.bounds];
    badge.contentView=labels;badge.tintColor=rgb(0x112747,.42);
    type(labels,@"O R B I T",58,NSMakeRect(0,56,510,75),NSFontWeightBold);
    type(labels,@"K I N E T I C     S T U D Y     /     4 K",15,NSMakeRect(0,32,510,26),NSFontWeightMedium);
    [field.superview addSubview:badge];[glass addObject:badge];
    if(proofMask&2)for(NSView *v in glass)v.hidden=YES;
    [CATransaction commit];
    stepStart=ns();measureStart=0;n=0;
}
- (void)paint:(double)t {
    [CATransaction begin];[CATransaction setDisableActions:YES];
    const int cards=(int)tiles.count;
    for(int j=0;j<cards;j++){
        const int index=cards-j-1;
        const int i=((index%perPlane)*13)%perPlane,l=index/perPlane;
        const double theta=t*(1.26+.09*l)+.39*i+2.095*l;
        const double phase=.008*i+.23*l;
        const double x0=i%11*235+118*(i/11%2)+l*77.0;
        const double v=370+100*(i/11%2)+62*l;
        double x=fmod(x0+30000*2585.+(i/11%2?1:-1)*v*t,2585.)-327;
        double y=60+(i/11)*239 + 56*sin(theta+phase)+51*sin(x*.003+t*2.35)+16*cos(2.7*t+l);
        double z=.88+.11*sin(theta*.96)+.06*cos(2.9*t+i);
        CALayer *c=tiles[j];
        c.position=CGPointMake(x,y);
        CATransform3D tr=CATransform3DIdentity;
        if(!(proofMask&4))tr.m34=-1./820.;
        if(!(proofMask&256)) {
            tr=CATransform3DRotate(tr,.37*sin(theta*1.7),0,1,0);
            tr=CATransform3DRotate(tr,.23*cos(theta*1.33),1,0,0);
        }
        if(!(proofMask&4096))tr=CATransform3DRotate(tr,.14*sin(theta*2.04),0,0,1);
        c.transform=CATransform3DScale(tr,z,z,1);
        c.opacity=l==0?.96f:(float)(.46+.16*cos(theta));
        if(proofMask&16)c.opacity=1;
        CALayer *ring=halos[j];
        ring.transform=CATransform3DMakeRotation(2.3*theta,0,0,1);
        glints[j].position=CGPointMake(105+201*cos(t*2.8+i*.7),111);
    }
    for(unsigned i=0;i+1<glass.count;i++){
        NSView *v=glass[i];
        double a=t*(.74+.017*i)+i*2*M_PI/(glass.count-1);
        double x=960+(621+122*cos(1.8*t+i))*cos(a);
        double y=540+(350+92*sin(1.7*t+i))*sin(a);
        [v setFrameOrigin:NSMakePoint(x-.5*v.frame.size.width,y-.5*v.frame.size.height)];
    }
    [CATransaction commit];
}
- (void)emit:(uint64_t)end {
    double cpu=usedMs()-cpu0;
    NSMutableArray *stamps=[NSMutableArray arrayWithCapacity:n];
    NSMutableArray *work=[NSMutableArray arrayWithCapacity:n];
    NSMutableArray *lead=[NSMutableArray arrayWithCapacity:n];
    for(unsigned i=0;i<n;i++){
        [stamps addObject:@(samples[i].time)];[work addObject:@(samples[i].cost)];[lead addObject:@(samples[i].lead)];
    }
    line(@{@"type":@"sample",@"level":@(depth),@"index":@(segment),@"start":@(measureStart),@"end":@(end),@"refresh":@(refresh),
          @"ticks":stamps,@"work_us":work,@"lead_us":lead,@"app_cpu_ms":@(cpu),@"cards":@(tiles.count),@"glass":@(glass.count),
          @"width":@(win.contentView.bounds.size.width*win.backingScaleFactor),
          @"height":@(win.contentView.bounds.size.height*win.backingScaleFactor),
          @"visible":@((win.occlusionState & NSWindowOcclusionStateVisible)!=0)});
}
- (void)tick:(CADisplayLink *)dl {
    uint64_t now=ns();
    if(!measureStart && now-stepStart>=settle){
        measureStart=now;cpu0=usedMs();n=0;
        line(@{@"type":@"start",@"index":@(segment),@"level":@(depth),@"mask":@(proofMask)});
    }
    if(measureStart && now-measureStart>=span){
        [self emit:now];
        if(++segment>=countTier){
            [source invalidate];
            if(hold){
                dispatch_after(dispatch_time(DISPATCH_TIME_NOW,hold*NSEC_PER_SEC),dispatch_get_main_queue(),^{[self stop];});
            }else [self stop];
            return;
        }
        [self build:tiers[segment]];
        return;
    }
    double elapsed=measureStart ? (double)(now-measureStart)*1e-9 : -((double)settle-(now-stepStart))*1e-9;
    double target=dl.targetTimestamp;
    [self paint:proof?1.25:elapsed];
    if(measureStart && n<samples.size()){
        samples[n++]={now,(uint32_t)((ns()-now)/1000),(int32_t)((target-CACurrentMediaTime())*1e6)};
    }
}
- (void)assets {
    sky=[CAGradientLayer layer];
    sky.frame=world.bounds;sky.colors=@[(__bridge id)rgb(0x060817).CGColor,(__bridge id)rgb(0x152440).CGColor,(__bridge id)rgb(0x11091F).CGColor];
    [world addSublayer:sky];
    art=[NSMutableArray new];
    for(int i=0;i<31;i++){CGImageRef im=artwork(i);[art addObject:(__bridge_transfer id)im];}
}
- (void)start {
    NSScreen *s=NSScreen.screens.firstObject;
    NSSize sz=s.frame.size;
    refresh=1.0/s.minimumRefreshInterval;
    if(sz.width!=1920||sz.height!=1080||s.backingScaleFactor!=2||refresh<100||refresh>250)exit(20);
    win=[[NSWindow alloc] initWithContentRect:s.frame styleMask:NSWindowStyleMaskBorderless backing:NSBackingStoreBuffered defer:NO screen:s];
    win.releasedWhenClosed=NO;win.level=NSFloatingWindowLevel;win.opaque=YES;
    win.ignoresMouseEvents=YES;
    win.backgroundColor=rgb(0x080E20);
    NSView *stage=[[NSView alloc]initWithFrame:NSMakeRect(0,0,1920,1080)];
    win.contentView=stage;stage.wantsLayer=YES;
    field=[[NSView alloc]initWithFrame:stage.bounds];field.wantsLayer=YES;
    [stage addSubview:field];
    world=field.layer;
    [self assets];
    [self build:tiers[0]];[self paint:0];
    [win orderFrontRegardless];
    source=[s displayLinkWithTarget:self selector:@selector(tick:)];
    if(!source)exit(22);
    CAFrameRateRange range=CAFrameRateRangeMake(60,s.maximumFramesPerSecond,s.maximumFramesPerSecond);
    source.preferredFrameRateRange=range;
    [source addToRunLoop:NSRunLoop.mainRunLoop forMode:NSRunLoopCommonModes];
    stepStart=ns();
    line(@{@"type":@"ready",@"refresh":@(refresh),@"start":@(stepStart)});
}
- (void)stop {
    [source invalidate];source=nil;
    [win orderOut:nil];[win close];win=nil;stopped=true;
    [NSApp stop:nil];
    [NSApp postEvent:[NSEvent otherEventWithType:NSEventTypeApplicationDefined location:NSZeroPoint
                                modifierFlags:0 timestamp:0 windowNumber:0 context:nil subtype:0 data1:0 data2:0]
              atStart:NO];
}
// The same animation rendered directly to a Metal texture without a display link.
// The compositor's live glass is measured only by the desktop workload.
- (int)throughput:(int)cards frames:(int)frames depth:(int)inFlight preview:(bool)preview {
    if(cards<55||cards>220||frames<15||frames>1600||inFlight<1||inFlight>3)return 41;
    id<MTLDevice> gpu=MTLCreateSystemDefaultDevice();
    id<MTLCommandQueue> queue=[gpu newCommandQueue];
    const int w=3840,h=2160;
    MTLTextureDescriptor *desc=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
         width:w height:h mipmapped:NO];
    desc.usage=MTLTextureUsageRenderTarget|MTLTextureUsageShaderRead;
    desc.storageMode=MTLStorageModePrivate;
    id<MTLTexture> dst=[gpu newTextureWithDescriptor:desc];
    if(!gpu||!queue||!dst)return 42;
    CARenderer *render=[CARenderer rendererWithMTLTexture:dst options:@{kCARendererMetalCommandQueue:queue}];
    if(!render)return 43;
    [CATransaction begin];[CATransaction setDisableActions:YES];
    CALayer *root=[CALayer layer];root.frame=CGRectMake(0,0,w,h);
    world=panel(root,CGRectMake(0,0,w*.5,h*.5));
    world.position=CGPointMake(w*.5,h*.5);world.transform=CATransform3DMakeScale(2,2,1);
    [self assets];[self build:cards];
    render.layer=root;render.bounds=root.bounds;
    [CATransaction commit];[CATransaction flush];
    auto readback=[&](bool save) -> id<MTLBuffer> {
        id<MTLBuffer> b=[gpu newBufferWithLength:(NSUInteger)(w*h*4) options:MTLResourceStorageModeShared];
        if(!b)return nil;
        id<MTLCommandBuffer> cb=[queue commandBuffer];
        id<MTLBlitCommandEncoder> blit=[cb blitCommandEncoder];
        if(!blit)return nil;
        [blit copyFromTexture:dst sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0,0,0)
            sourceSize:MTLSizeMake(w,h,1) toBuffer:b destinationOffset:0 destinationBytesPerRow:w*4 destinationBytesPerImage:w*h*4];
        [blit endEncoding];[cb commit];[cb waitUntilCompleted];
        if(cb.status!=MTLCommandBufferStatusCompleted)return nil;
        if(save){
            CGColorSpaceRef cs=CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
            CGContextRef ctx=CGBitmapContextCreate(b.contents,w,h,8,w*4,cs,(CGBitmapInfo)kCGImageAlphaPremultipliedFirst|kCGBitmapByteOrder32Little);
            if(!ctx)return nil;
            CGImageRef image=CGBitmapContextCreateImage(ctx);
            NSBitmapImageRep *bmp=[[NSBitmapImageRep alloc]initWithCGImage:image];
            NSData *png=[bmp representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
            BOOL ok=[png writeToFile:@"orbit-preview.png" options:NSDataWritingWithoutOverwriting error:nil];
            CGImageRelease(image);CGContextRelease(ctx);CGColorSpaceRelease(cs);
            if(!ok)return nil;
        }
        return b;
    };
    auto draw=[&](int i) {
        [self paint:i/120.];
        [CATransaction flush];
        [render beginFrameAtTime:CACurrentMediaTime() timeStamp:nullptr];
        [render addUpdateRect:root.bounds];
        [render render];
        [render endFrame];
    };
    for(int j=-20;j<0;j++)@autoreleasepool{draw(j);}
    id<MTLBuffer> first=readback(false);
    if(!first)return 44;
    id<MTLCommandBuffer> fences[3]={nil,nil,nil};
    std::vector<uint64_t> marks;marks.reserve(frames+1);
    std::vector<uint64_t> submit;submit.reserve(frames);
    line(@{@"type":@"start",@"level":@(cards),@"depth":@(inFlight)});
    double cpuStart=usedMs();
    uint64_t t0=ns();marks.push_back(t0);
    for(int j=0;j<frames;j++)@autoreleasepool {
        uint64_t a=ns();
        draw(j);
        id<MTLCommandBuffer> fence=[queue commandBuffer];
        if(!fence)return 45;
        [fence commit];
        fences[j%inFlight]=fence;
        submit.push_back((ns()-a)/1000);
        if(j+1>=inFlight){
            int k=(j+1)%inFlight;
            [fences[k] waitUntilCompleted];
            if(fences[k].status!=MTLCommandBufferStatusCompleted)return 46;
            fences[k]=nil;marks.push_back(ns());
        }
    }
    for(int k=frames+1-inFlight;k<frames;k++){
        id<MTLCommandBuffer> end=fences[k%inFlight];[end waitUntilCompleted];
        if(end.status!=MTLCommandBufferStatusCompleted)return 47;
        marks.push_back(ns());
    }
    uint64_t t1=marks.back();double cpu=usedMs()-cpuStart;
    line(@{@"type":@"drained",@"start":@(t0),@"end":@(t1)});
    id<MTLBuffer> finalPixels=readback(preview);
    if(!finalPixels)return 48;
    const uint32_t *p=(const uint32_t *)first.contents,*q=(const uint32_t *)finalPixels.contents;
    uint32_t changed=0,opaque=0;
    uint64_t sum=14695981039346656037ull;
    for(int j=0;j<w*h;j++){
        changed+=p[j]!=q[j];opaque+=q[j]>>24==255;
        sum=(sum^q[j])*1099511628211ull;
    }
    NSMutableArray *delta=[NSMutableArray arrayWithCapacity:frames];
    NSMutableArray *encode=[NSMutableArray arrayWithCapacity:frames];
    for(int j=0;j<frames;j++){[delta addObject:@((marks[j+1]-marks[j])/1000)];[encode addObject:@(submit[j])];}
    line(@{@"type":@"offscreen",@"width":@(w),@"height":@(h),@"level":@(cards),@"frames":@(frames),
        @"depth":@(inFlight),@"start":@(t0),@"end":@(t1),@"cpu_ms":@(cpu),@"elapsed_ms":@((t1-t0)*1e-6),
        @"fps":@(1e9*frames/(t1-t0)),@"interval_us":delta,@"encode_us":encode,
        @"changed":@(changed),@"opaque":@(opaque),@"checksum":[NSString stringWithFormat:@"%016llx",sum]});
    render.layer=nil;
    return changed>w*h/10 && opaque>w*h*.97?0:49;
}
@end
int main(int argc,const char **argv) {
    @autoreleasepool {
        if(argc<5||argc>22)return 10;
        if(!strcmp(argv[1],"offscreen")){
            [NSApplication sharedApplication];
            [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
            return [[Orbit new]throughput:atoi(argv[2]) frames:atoi(argv[3]) depth:atoi(argv[4])
                                  preview:argc==6&&!strcmp(argv[5],"preview")];
        }
        proof=!strcmp(argv[1],"check");
        span=proof?950000000:(uint64_t)atoi(argv[1])*1000000;settle=(uint64_t)atoi(argv[2])*1000000;
        hold=(unsigned)atoi(argv[3]);
        if(span<800000000||span>45000000000ull||settle<300000000||settle>5000000000ull||hold>25)return 11;
        for(int k=4;k<argc;k++) {
            int v=atoi(argv[k]);
            if(proof){layouts[countTier]=v;v=71;}
            if(v<perPlane||v>220)return 12;
            tiers[countTier++]=v;
        }
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        Orbit *runner=[Orbit new];
        __block bool timeout=false;
        dispatch_async(dispatch_get_main_queue(),^{[runner start];});
        double limit=10.+hold+countTier*(3.+(span+settle)*1e-9);
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW,(int64_t)(limit*NSEC_PER_SEC)),
            dispatch_get_main_queue(),^{timeout=true;[runner stop];});
        [NSApp run];
        if(timeout||!stopped)return 13;
    }
    return 0;
}

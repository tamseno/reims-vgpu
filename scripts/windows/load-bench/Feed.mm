// Reproducible AppKit catalog. The artwork and index are local test data.
// The host sends real wheel events to the isolated VM and watches its window.
#import <AppKit/AppKit.h>
#import <ImageIO/ImageIO.h>
#import <CommonCrypto/CommonDigest.h>
#include <libproc.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <fcntl.h>
#include <unistd.h>
#include <time.h>
#include <cmath>
#include <array>
#include <atomic>
#include <vector>
#include <algorithm>
#include <string>

namespace {
constexpr int groups=22;
struct Shape {int cols,rows,height;};
static Shape layout(int g) {
    if(g==0)return {1,1,310};
    if(g==1)return {3,1,130};
    if(g%4==3)return {5,1,236};
    if(g%4==1)return {3,1,266};
    return {3,3,88};
}
static int capacity(int g) {
    return layout(g).rows*layout(g).cols*(g<2 ? 1:3);
}
static int first(int g) {
    int count=0;
    for(int k=0;k<g;++k)count+=capacity(k);
    return count;
}
static double ms(){return clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW)/1e6;}
static void die(const char *what) {
    fprintf(stderr,"catalog: %s\n",what);exit(6);
}
static void sendLine(NSDictionary *d) {
    NSData *data=[NSJSONSerialization dataWithJSONObject:d options:0 error:nullptr];
    if(!data)die("json");
    fwrite(data.bytes,1,data.length,stdout);puts("");fflush(stdout);
}
static uint64_t diskBytes(){
    struct rusage_info_v2 usage{};
    if(proc_pid_rusage(getpid(),RUSAGE_INFO_V2,reinterpret_cast<rusage_info_t *>(&usage)))
        die("process I/O");
    return usage.ri_diskio_bytesread;
}
static auto path(int n){return "presentation.noindex/item-"+std::to_string(n)+".jpg";}
static NSColor *tone(int n, CGFloat brightness) {
    return [NSColor colorWithSRGBRed:0.06+brightness*(.45+.39*cos(2.1*n))
        green:0.06+brightness*(.46+.37*cos(2.1*n+2.09))
        blue:0.08+brightness*(.48+.38*cos(2.1*n+4.18)) alpha:1];
}
static void stage() {
    if(mkdir("presentation.noindex",0700))die("folder");
    auto cs=CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    uint32_t seed=348951;
    size_t total=0;
    for(int g=0;g<groups;++g) {
        Shape sh=layout(g);
        for(int j=0;j<capacity(g);++j) @autoreleasepool {
            int n=first(g)+j;
            int w=g==0?2048:sh.rows==3?320:sh.cols==5?680:968;
            int h=g==0?512:sh.rows==3?320:sh.cols==5?400:514;
            std::vector<unsigned char> pixels(w*h*4);
            auto ctx=CGBitmapContextCreate(pixels.data(),w,h,8,w*4,cs,kCGImageAlphaNoneSkipLast);
            if(!ctx)die("context");
            NSArray *colors=@[(__bridge id)tone(n,.52).CGColor,(__bridge id)tone(n+1,1).CGColor];
            auto gradient=CGGradientCreateWithColors(cs,(__bridge CFArrayRef)colors,nullptr);
            CGContextDrawLinearGradient(ctx,gradient,CGPointZero,CGPointMake(w,h),0);
            CGGradientRelease(gradient);
            CGContextTranslateCTM(ctx,w*(g==0?.73:.5),h*.50);
            CGContextRotateCTM(ctx,n*.81);
            CGContextSetLineWidth(ctx,h*.052);
            for(int r=0;r<6;r++) {
                CGFloat b=h*(.16+r*.072);
                CGContextRotateCTM(ctx,1.37);
                CGContextSetRGBStrokeColor(ctx,1,1,1,.69-r*.079);
                CGContextSetLineCap(ctx,kCGLineCapRound);
                CGContextAddArc(ctx,0,0,b,.12,3.62+.2*std::sin(n),false);
                CGContextStrokePath(ctx);
                CGContextSetRGBFillColor(ctx,1,.93,.71,.97);
                CGContextFillEllipseInRect(ctx,CGRectMake(b-.041*h,-.041*h,.082*h,.082*h));
            }
            CGContextSetRGBFillColor(ctx,1,1,1,.94);
            int count=3+n%5;
            for(int i=0;i<count;i++) {
                double a=6.283185307*i/count;
                auto x=h*.127*cos(a),y=h*.127*sin(a);
                if(i)CGContextAddLineToPoint(ctx,x,y);else CGContextMoveToPoint(ctx,x,y);
            }
            CGContextClosePath(ctx);CGContextFillPath(ctx);CGContextFlush(ctx);
            for(size_t k=0;k<pixels.size();k+=4) {
                seed^=seed<<13;seed^=seed>>17;seed^=seed<<5;
                const int v=(int)(seed%31)-15;
                for(int ch=0;ch<3;ch++) pixels[k+ch]=std::clamp(int(pixels[k+ch])+v,0,255);
            }
            auto image=CGBitmapContextCreateImage(ctx);CGContextRelease(ctx);
            if(!image)die("asset");
            auto bytes=[NSMutableData data];
            auto writer=CGImageDestinationCreateWithData((__bridge CFMutableDataRef)bytes,CFSTR("public.jpeg"),1,nil);
            if(!writer)die("encoder");
            NSDictionary *opts=@{(__bridge NSString*)kCGImageDestinationLossyCompressionQuality:@.91};
            CGImageDestinationAddImage(writer,image,(__bridge CFDictionaryRef)opts);
            if(!CGImageDestinationFinalize(writer))die("jpeg");
            CFRelease(writer);CGImageRelease(image);
            int fd=open(path(n).c_str(),O_CREAT|O_WRONLY|O_EXCL|O_NOFOLLOW,0600);
            if(fd<0||fcntl(fd,F_NOCACHE,1)||write(fd,bytes.bytes,bytes.length)!=(ssize_t)bytes.length||
               fsync(fd)||close(fd))die("stage");
            total+=bytes.length;
        }
    }
    CGColorSpaceRelease(cs);
    printf("Staged %d local JPEGs (%zu bytes)\n",first(groups),total);
}
static NSString *title(int n) {
    NSArray *names=@[@"Arc Notes",@"Wild Places",@"Paper Planets",@"Night Shift",@"Sky Almanac",
                     @"Orchid",@"Pocket Atlas",@"Field Recordings",@"Signal Studio",@"Studio Lens",
                     @"Playground",@"Cloud Radio",@"Photo Stack",@"Fast Forward",@"Coastal Trails"];
    return [NSString stringWithFormat:@"%@  %02d",names[n%names.count],n+1];
}
static NSTextField *feedLabel(NSString *text,CGFloat size,CGFloat weight,NSColor *color) {
    auto l=[NSTextField labelWithString:text];l.font=[NSFont systemFontOfSize:size weight:weight];
    l.textColor=color;l.lineBreakMode=NSLineBreakByTruncatingTail;return l;
}
struct AssetStats {
    double request{},begin{},read{},ready{},applied{},shown{},left{};
    size_t bytes{};
    int seen{};
};
static double origin;
static std::array<AssetStats,512> detailed;

static NSImage *decode(int n,int dimension) {
    auto &s=detailed[n];
    s.begin=ms()-origin;
    int file=open(path(n).c_str(),O_RDONLY|O_NOFOLLOW);
    struct stat st{};
    if(file<0||fstat(file,&st)||!S_ISREG(st.st_mode)||st.st_uid!=getuid()||
        st.st_size<200||st.st_size>4000000||fcntl(file,F_NOCACHE,1)||
        fcntl(file,F_RDAHEAD,0)) die("asset file");
    s.bytes=st.st_size;
    auto body=[NSMutableData dataWithLength:s.bytes];
    if(pread(file,body.mutableBytes,s.bytes,0)!=st.st_size||close(file))die("asset read");
    s.read=ms()-origin;
    auto src=CGImageSourceCreateWithData((__bridge CFDataRef)body,nil);
    if(!src)die("image source");
    NSDictionary *options=@{(__bridge NSString*)kCGImageSourceCreateThumbnailFromImageAlways:@YES,
                         (__bridge NSString*)kCGImageSourceThumbnailMaxPixelSize:@(dimension),
                         (__bridge NSString*)kCGImageSourceShouldCacheImmediately:@YES};
    auto cg=CGImageSourceCreateThumbnailAtIndex(src,0,(__bridge CFDictionaryRef)options);
    if(!cg||!CGImageGetWidth(cg)||!CGImageGetHeight(cg))die("asset decode");
    auto art=[[NSImage alloc]initWithCGImage:cg size:NSZeroSize];
    CGImageRelease(cg);CFRelease(src);
    s.ready=ms()-origin;
    return art;
}
}

@interface FeedCell:NSCollectionViewItem
@property(nonatomic)NSInteger ordinal;
@property(nonatomic,strong)NSImageView *poster;
@property(nonatomic,strong)NSTextField *heading;
@property(nonatomic,strong)NSTextField *subtitle;
@property(nonatomic,strong)NSButton *inspect;
@property(nonatomic,strong)NSTextField *caption;
@property(nonatomic,strong)NSButton *favorite;
- (void)configure:(NSInteger)idx width:(CGFloat)w height:(CGFloat)h;
@end

@implementation FeedCell
- (void)loadView {
    self.view=[[NSView alloc]initWithFrame:NSMakeRect(0,0,220,88)]; self.view.wantsLayer=YES;
    self.poster=[NSImageView new];
    self.poster.wantsLayer=YES;self.poster.layer.masksToBounds=YES;
    self.poster.imageScaling=NSImageScaleAxesIndependently;
    self.heading=feedLabel(@"",15,NSFontWeightSemibold,NSColor.labelColor);
    self.subtitle=feedLabel(@"",12,NSFontWeightRegular,NSColor.secondaryLabelColor);
    self.inspect=[NSButton buttonWithTitle:@"View" target:nil action:nil];
    self.inspect.bezelStyle=NSBezelStyleRounded;
    self.caption=feedLabel(@"",11,NSFontWeightMedium,NSColor.tertiaryLabelColor);
    self.favorite=[NSButton buttonWithTitle:@"•••" target:nil action:nil];
    self.favorite.bezelStyle=NSBezelStyleRounded;
    for(NSView *view in @[self.poster,self.heading,self.subtitle,self.inspect,self.caption,self.favorite]) {
        [self.view addSubview:view];
        auto tracking=[[NSTrackingArea alloc]initWithRect:NSZeroRect
            options:NSTrackingMouseEnteredAndExited|NSTrackingActiveAlways|NSTrackingInVisibleRect
            owner:self userInfo:nil];
        [view addTrackingArea:tracking];
    }
}
- (void)mouseEntered:(NSEvent*)event { self.heading.textColor=NSColor.controlAccentColor; }
- (void)mouseExited:(NSEvent*)event { self.heading.textColor=NSColor.labelColor; }
- (void)configure:(NSInteger)idx width:(CGFloat)w height:(CGFloat)h {
    (void)self.view;
    self.ordinal=idx;
    self.heading.stringValue=title((int)idx);
    self.heading.textColor=NSColor.labelColor;
    self.subtitle.stringValue=@[@"Photography & video",@"A new way to listen",@"The creative toolkit",@"Made for your desktop"][idx%4];
    self.poster.image=nil;
    self.poster.layer.backgroundColor=tone((int)idx,.42).CGColor;
    self.poster.layer.cornerRadius=13;
    self.inspect.hidden=h>=150;
    self.favorite.hidden=h<150;
    self.caption.hidden=h>=150;
    self.caption.stringValue=@"★ ★ ★ ★ ☆     4.6";
    self.favorite.frame=NSMakeRect(w-67,17,58,31);
    if(h<150) {
        auto side=std::min(h-15.,76.);
        self.poster.frame=NSMakeRect(5,(h-side)/2,side,side);
        self.heading.frame=NSMakeRect(side+17,h/2,w-side-117,21);
        self.subtitle.frame=NSMakeRect(side+17,h/2-16,w-side-117,18);
        self.caption.frame=NSMakeRect(side+17,h/2-33,w-side-117,17);
        self.inspect.frame=NSMakeRect(w-84,(h-30)/2,78,30);
    } else {
        self.poster.frame=NSMakeRect(3,58,w-6,h-62);
        self.heading.frame=NSMakeRect(5,30,w-80,23);
        self.subtitle.frame=NSMakeRect(5,9,w-80,20);
    }
}
@end

@interface Feed:NSObject<NSCollectionViewDelegate>
@property(nonatomic,strong)NSWindow* win;
@property(nonatomic,strong)NSCollectionView* list;
@property(nonatomic,strong)NSScrollView* scroll;
@property(nonatomic,strong)NSCollectionViewDiffableDataSource<NSNumber*,NSNumber*> *source;
@property(nonatomic,strong)NSMutableArray *batches;
@property(nonatomic)int loaded;
@property(nonatomic,strong)NSOperationQueue* queue;
@property(nonatomic,strong)NSMutableDictionary<NSNumber*,NSImage*>* cache;
@property(nonatomic,strong)NSMutableDictionary<NSNumber*,FeedCell*>* cells;
@property(nonatomic,strong)NSMutableArray* offsets;
@property(nonatomic,strong)NSMutableArray* rects;
@property(nonatomic)double shown, stopAt;
@property(nonatomic)uint64_t bytes0;
@property(nonatomic)BOOL stopping;
- (void)run;
- (void)finish;
@end
@implementation Feed
- (void)append {
    if(self.loaded>=groups || self.stopping)return;
    auto snapshot=self.source.snapshot;
    auto t=ms()-origin;
    int limit=std::min(self.loaded==0 ? 6 : self.loaded+4,groups);
    for(int index=self.loaded;index<limit;++index) {
        [snapshot appendSectionsWithIdentifiers:@[@(index)]];
        auto ids=[NSMutableArray array];
        for(int j=first(index);j<first(index+1);++j)[ids addObject:@(j)];
        [snapshot appendItemsWithIdentifiers:ids intoSectionWithIdentifier:@(index)];
    }
    self.loaded=limit;
    [self.source applySnapshot:snapshot animatingDifferences:NO];
    [self.batches addObject:@[@(self.loaded),@(t),@(ms()-origin)]];
}
- (NSCollectionViewItem*)collectionView:(NSCollectionView*)list itemForRepresentedObjectAtIndexPath:(NSIndexPath*)idx {
    auto cell=(FeedCell *)[list makeItemWithIdentifier:@"FeedCell" forIndexPath:idx];
    const int n=first((int)idx.section)+(int)idx.item;
    const auto shape=layout((int)idx.section);
    [cell configure:n width:(list.bounds.size.width-54)/shape.cols-20 height:shape.height-12];
    self.cells[@(n)]=cell;
    NSImage *hit=self.cache[@(n)];
    auto &s=detailed[n];
    if(hit){cell.poster.image=hit;if(!s.applied)s.applied=ms()-origin;}
    else if(!s.request) {
        s.request=ms()-origin;
        int dim=std::min(2000,std::max(136,int(cell.poster.frame.size.width*2)));
        [self.queue addOperationWithBlock:^{
            @autoreleasepool {
                NSImage *art=decode(n,dim);
                dispatch_async(dispatch_get_main_queue(),^{
                    self.cache[@(n)]=art;
                    FeedCell *live=self.cells[@(n)];
                    if(live && live.ordinal==n) {
                        live.poster.image=art;
                        detailed[n].applied=ms()-origin;
                    }
                });
            }
        }];
    }
    return cell;
}
- (void)collectionView:(NSCollectionView*)list willDisplayItem:(NSCollectionViewItem*)item
 forRepresentedObjectAtIndexPath:(NSIndexPath*)idx {
    auto cell=(FeedCell*)item;
    int n=(int)cell.ordinal; auto &s=detailed[n];
    if(!s.seen) {
        s.shown=ms()-origin;
        auto b=cell.poster.frame;
        const int section=(int)idx.section;
        auto sh=layout(section);
        double top=22.+(idx.item%sh.rows)*sh.height;
        for(int k=0;k<section;k++)top+=layout(k).height*layout(k).rows+38;
        double x=37.+(idx.item/sh.rows)*(list.bounds.size.width-54)/sh.cols;
        [self.rects addObject:@[@(n),@(x+b.origin.x),@(top+sh.height-12-NSMaxY(b)),@(b.size.width),@(b.size.height)]];
    }
    ++s.seen;
}
- (void)collectionView:(NSCollectionView*)list didEndDisplayingItem:(NSCollectionViewItem*)item
 forRepresentedObjectAtIndexPath:(NSIndexPath*)idx {
    int n=first((int)idx.section)+(int)idx.item;
    detailed[n].left=ms()-origin;
    if(self.cells[@(n)]==item && [(FeedCell*)item ordinal]==n)[self.cells removeObjectForKey:@(n)];
}
- (void)changed:(NSNotification*)note {
    auto rect=self.scroll.documentVisibleRect;
    [self.offsets addObject:@[@(ms()-origin),@(rect.origin.y)]];
    if(self.loaded<groups && rect.origin.y>240+(self.loaded-6)*268) {
        int wanted=self.loaded;
        dispatch_async(dispatch_get_main_queue(),^{
            if(self.loaded==wanted)[self append];
        });
    }
}
- (void)run {
    self.bytes0=diskBytes();
    self.cache=[NSMutableDictionary dictionary];self.cells=[NSMutableDictionary dictionary];
    self.offsets=[NSMutableArray array];self.rects=[NSMutableArray array];
    self.queue=[NSOperationQueue new];self.queue.maxConcurrentOperationCount=4;
    self.queue.qualityOfService=NSQualityOfServiceUtility;
    auto screen=NSScreen.mainScreen;
    if(screen.frame.size.width!=1920||screen.frame.size.height!=1080||screen.backingScaleFactor!=2)die("display");
    self.win=[[NSWindow alloc]initWithContentRect:NSMakeRect(240,90,1680,932)
      styleMask:NSWindowStyleMaskBorderless backing:NSBackingStoreBuffered defer:NO screen:screen];
    self.win.releasedWhenClosed=NO;
    self.win.level=NSFloatingWindowLevel;
    self.win.appearance=[NSAppearance appearanceNamed:NSAppearanceNameDarkAqua];
    self.win.backgroundColor=[NSColor colorWithWhite:.125 alpha:1];
    self.win.contentView.wantsLayer=YES;
    auto rail=[[NSVisualEffectView alloc]initWithFrame:NSMakeRect(0,0,212,932)];
    rail.material=NSVisualEffectMaterialSidebar;rail.blendingMode=NSVisualEffectBlendingModeBehindWindow;
    rail.state=NSVisualEffectStateActive;
    [self.win.contentView addSubview:rail];
    int y=845;
    for(NSString *s in @[@"Gallery",@"Discover",@"Highlights",@"Studio",@"Photography",@"Music",@"Explore",@"Collections"]) {
        auto t=feedLabel(s,y==845?25:15,y==845?NSFontWeightBold:NSFontWeightMedium,NSColor.labelColor);
        t.frame=NSMakeRect(23,y,166,36);[rail addSubview:t];
        y-=y==845?83:48;
    }
    auto header=feedLabel(@"Discover",26,NSFontWeightBold,NSColor.labelColor);
    header.frame=NSMakeRect(241,871,1150,39);[self.win.contentView addSubview:header];
    self.scroll=[[NSScrollView alloc]initWithFrame:NSMakeRect(212,8,1468,850)];
    self.scroll.drawsBackground=NO;self.scroll.hasVerticalScroller=YES;
    self.scroll.scrollerStyle=NSScrollerStyleOverlay;self.scroll.autohidesScrollers=YES;
    self.list=[[NSCollectionView alloc]initWithFrame:self.scroll.contentView.bounds];
    self.list.wantsLayer=YES;self.list.backgroundColors=@[[NSColor colorWithWhite:.125 alpha:1]];
    self.list.selectable=NO;
    [self.list registerClass:FeedCell.class forItemWithIdentifier:@"FeedCell"];
    self.list.collectionViewLayout=[[NSCollectionViewCompositionalLayout alloc]
        initWithSectionProvider:^NSCollectionLayoutSection *(NSInteger index,id<NSCollectionLayoutEnvironment> env) {
        (void)env;
        auto sh=layout((int)index);
        auto size=[NSCollectionLayoutSize sizeWithWidthDimension:[NSCollectionLayoutDimension fractionalWidthDimension:1]
            heightDimension:[NSCollectionLayoutDimension absoluteDimension:sh.height]];
        auto item=[NSCollectionLayoutItem itemWithLayoutSize:size];
        item.contentInsets=NSDirectionalEdgeInsetsMake(6,10,6,10);
        auto groupSize=[NSCollectionLayoutSize
           sizeWithWidthDimension:[NSCollectionLayoutDimension fractionalWidthDimension:1./sh.cols]
           heightDimension:[NSCollectionLayoutDimension absoluteDimension:sh.rows*sh.height]];
        auto row=[NSCollectionLayoutGroup verticalGroupWithLayoutSize:groupSize subitem:item count:sh.rows];
        auto sec=[NSCollectionLayoutSection sectionWithGroup:row];
        sec.orthogonalScrollingBehavior=NSCollectionLayoutSectionOrthogonalScrollingBehaviorContinuousGroupLeadingBoundary;
        sec.contentInsets=NSDirectionalEdgeInsetsMake(16,27,22,27);
        return sec;
    }];
    self.list.delegate=self;
    __weak Feed* owner=self;
    self.batches=[NSMutableArray array];
    self.source=[[NSCollectionViewDiffableDataSource alloc] initWithCollectionView:self.list
        itemProvider:^NSCollectionViewItem *(NSCollectionView *cv,NSIndexPath *ip,id identifier) {
            (void)identifier;
            return [owner collectionView:cv itemForRepresentedObjectAtIndexPath:ip];
        }];
    self.scroll.documentView=self.list;
    [self.win.contentView addSubview:self.scroll];
    self.scroll.contentView.postsBoundsChangedNotifications=YES;
    [[NSNotificationCenter defaultCenter]addObserver:self selector:@selector(changed:)
        name:NSViewBoundsDidChangeNotification object:self.scroll.contentView];
    [self.win orderFrontRegardless];
    self.shown=ms()-origin;
    [self append];
    [self changed:nil];
    sendLine(@{@"type":@"ready",@"time":@(self.shown),@"count":@(first(groups))});
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY,0),^{
        char line[16];
        if(!fgets(line,sizeof(line),stdin))line[0]=0;
        dispatch_async(dispatch_get_main_queue(),^{[self finish];});
    });
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 18*NSEC_PER_SEC),dispatch_get_main_queue(),^{[self finish];});
}
- (void)finish {
    if(self.stopping)return;
    self.stopping=YES;
    [self changed:nil];
    auto size=self.list.bounds.size;
    auto pos=self.scroll.documentVisibleRect;
    const double end=ms()-origin;
    auto bytes=diskBytes()-self.bytes0;
    [self.win orderOut:nil];
    [self.queue cancelAllOperations];
    [self.queue waitUntilAllOperationsAreFinished];
    NSMutableArray *out=[NSMutableArray array];
    for(int n=0;n<first(groups);n++) {
        const auto &s=detailed[n];
        if(s.request)[out addObject:@[@(n),@(s.request),@(s.begin),@(s.read),@(s.ready),
            @(s.applied),@(s.shown),@(s.left),@(s.bytes),@(s.seen)]];
    }
    sendLine(@{@"type":@"result",@"origin":@(origin),@"end":@(end),@"shown":@(self.shown),
        @"offsets":self.offsets,@"batches":self.batches,@"assets":out,@"rects":self.rects,@"decoded":@(self.cache.count),
        @"reads":@(bytes),@"height":@(size.height),@"width":@(size.width),@"visibleHeight":@(pos.size.height)});
    [NSApp stop:nil];
    exit(0);
}
@end
int main(int argc,char**argv){
    @autoreleasepool {
        if(!getuid()||access(".load-guard",F_OK)||argc!=2)return 2;
        if(!strcmp(argv[1],"stage")){stage();return 0;}
        if(strcmp(argv[1],"run"))return 3;
        origin=ms();
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        Feed *app=[Feed new];
        dispatch_async(dispatch_get_main_queue(),^{[app run];});
        [NSApp run];
    }
    return 0;
}

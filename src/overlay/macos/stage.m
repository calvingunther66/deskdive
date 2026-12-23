// The agent's presence on screen: a glow around each display, a pointer of its
// own and the glass behind the HUD. Core Animation runs all of it in the window
// server, so nothing here waits for the HUD worker's bitmap frames.
//
// Everything runs on the main thread.
#import <AppKit/AppKit.h>
#import <QuartzCore/QuartzCore.h>
#include <dlfcn.h>
#include <unistd.h>

enum { CUE_OFF = 0, CUE_HELD = 1, CUE_ACTIVE = 2 };

static const CGFloat GLOW_RADIUS = 12, GLOW_SPREAD = 56;
static const CGFloat RIPPLE_RADIUS = 24;
static const CFTimeInterval GLIDE = 0.015, SETTLE = 0.1, FADE = 0.15;

static CGColorRef orange(CGFloat alpha) {
    return [NSColor colorWithSRGBRed:1 green:107 / 255. blue:44 / 255. alpha:alpha].CGColor;
}

static BOOL reduce_motion(void) {
    return NSWorkspace.sharedWorkspace.accessibilityDisplayShouldReduceMotion;
}

// macOS ignores a hidden cursor unless the hiding application is frontmost, and
// DeskDive never is. This connection property is the only way around that. If
// it ever goes away, both pointers show. The window server restores the cursor
// when the process exits, however it exits.
static void hide_system_cursor(BOOL hide) {
    static BOOL hidden = NO;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        int (*connection)(void) = dlsym(RTLD_DEFAULT, "CGSMainConnectionID");
        int (*set)(int, int, CFStringRef, CFTypeRef) =
            dlsym(RTLD_DEFAULT, "CGSSetConnectionProperty");
        if (connection && set) {
            set(connection(), connection(), CFSTR("SetsCursorInBackground"), kCFBooleanTrue);
        }
    });
    if (hidden == hide) return;
    hidden = hide;
    if (hide) {
        CGDisplayHideCursor(kCGDirectMainDisplay);
    } else {
        CGDisplayShowCursor(kCGDirectMainDisplay);
    }
}

// One corner-to-corner tile. contentsCenter stretches its middle over a display
// of any size, so the glow costs a few kilobytes and no redraws.
static CGImageRef glow_tile(CGFloat scale) CF_RETURNS_RETAINED {
    const size_t margin = (size_t)ceil((GLOW_RADIUS + GLOW_SPREAD) * scale);
    const size_t side = 2 * margin + 1;
    CGColorSpaceRef space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    CGContextRef context = CGBitmapContextCreate(
        NULL, side, side, 8, side * 4, space, (uint32_t)kCGImageAlphaPremultipliedLast);
    CGColorSpaceRelease(space);
    if (!context) return NULL;
    uint8_t *pixels = CGBitmapContextGetData(context);
    const CGFloat half = side / 2., inner = half - GLOW_RADIUS * scale;
    for (size_t row = 0; row < side; row++) {
        for (size_t column = 0; column < side; column++) {
            CGFloat x = fabs(column + 0.5 - half) - inner;
            CGFloat y = fabs(row + 0.5 - half) - inner;
            CGFloat outside = hypot(fmax(x, 0), fmax(y, 0)) + fmin(fmax(x, y), 0);
            // Points in from the edge. A square corner stays fully lit.
            CGFloat depth = fmax(GLOW_RADIUS - outside / scale, 0);
            CGFloat fade = fmax(1 - depth / GLOW_SPREAD, 0);
            CGFloat line = exp(-pow(depth / 2.4, 2));
            CGFloat haze = 0.6 * exp(-depth / 15) * fade * fade;
            CGFloat alpha = fmin(0.9 * line + haze, 1);
            uint8_t *pixel = pixels + 4 * (row * side + column);
            pixel[0] = (uint8_t)lround(255 * alpha);
            pixel[1] = (uint8_t)lround((100 + 30 * line) * alpha);
            pixel[2] = (uint8_t)lround((36 + 34 * line) * alpha);
            pixel[3] = (uint8_t)lround(255 * alpha);
        }
    }
    CGImageRef image = CGBitmapContextCreateImage(context);
    CGContextRelease(context);
    return image;
}

// The tip is the origin and y runs up, as in the layer.
static CGPathRef arrow_path(void) CF_RETURNS_RETAINED {
    CGMutablePathRef path = CGPathCreateMutable();
    CGPathMoveToPoint(path, NULL, 0, 0);
    CGPathAddLineToPoint(path, NULL, 5.6, -18.6);
    CGPathAddLineToPoint(path, NULL, 9.4, -9.4);
    CGPathAddLineToPoint(path, NULL, 18.6, -5.6);
    CGPathCloseSubpath(path);
    return path;
}

static CAShapeLayer *arrow_shape(CGPathRef path, CGColorRef color, CGFloat width, CGFloat scale) {
    CAShapeLayer *shape = [CAShapeLayer layer];
    shape.path = path;
    shape.fillColor = color;
    shape.strokeColor = color;
    shape.lineWidth = width;
    shape.lineJoin = kCALineJoinRound;
    shape.contentsScale = scale;
    return shape;
}

static CALayer *arrow_layer(CGFloat scale) {
    CGPathRef path = arrow_path();
    CALayer *arrow = [CALayer layer];
    CAShapeLayer *rim = arrow_shape(path, NSColor.whiteColor.CGColor, 5.5, scale);
    rim.shadowColor = NSColor.blackColor.CGColor;
    rim.shadowOpacity = 0.32;
    rim.shadowRadius = 3.5;
    rim.shadowOffset = CGSizeMake(0, -1.5);
    [arrow addSublayer:rim];

    CAGradientLayer *fill = [CAGradientLayer layer];
    fill.frame = CGRectMake(-4, -24, 28, 28);
    fill.colors = @[
        (id)[NSColor colorWithSRGBRed:1 green:0.55 blue:0.27 alpha:1].CGColor,
        (id)[NSColor colorWithSRGBRed:0.96 green:0.33 blue:0.1 alpha:1].CGColor,
    ];
    fill.startPoint = CGPointMake(0, 1);
    fill.endPoint = CGPointMake(0.8, 0.2);
    CAShapeLayer *mask = arrow_shape(path, NSColor.blackColor.CGColor, 1.8, scale);
    mask.position = CGPointMake(4, 24);
    fill.mask = mask;
    [arrow addSublayer:fill];
    CGPathRelease(path);
    arrow.transform = CATransform3DMakeScale(1.15, 1.15, 1);
    return arrow;
}

@interface DeskDiveStage : NSView
@end

@implementation DeskDiveStage {
    CALayer *_glow, *_pointer, *_arrow;
    CGFloat _scale;
    int _cue;
    BOOL _yielded, _paused;
    int64_t _marker;
    CGPoint _at;
    CFTimeInterval _last, _moved;
    id _ticker, _monitor;
    NSTimer *_watch;
}

- (instancetype)initWithFrame:(NSRect)frame marker:(int64_t)marker {
    if (!(self = [super initWithFrame:frame])) return nil;
    _marker = marker;
    _scale = 1;
    for (NSScreen *screen in NSScreen.screens) _scale = fmax(_scale, screen.backingScaleFactor);
    self.layer = [CALayer layer];
    self.wantsLayer = YES;
    _glow = [CALayer layer];
    _glow.opacity = 0;
    [self.layer addSublayer:_glow];
    _arrow = arrow_layer(_scale);
    _pointer = [CALayer layer];
    _pointer.opacity = 0;
    _pointer.zPosition = 1;
    [_pointer addSublayer:_arrow];
    [self.layer addSublayer:_pointer];
    return self;
}

- (void)addDisplay:(CGRect)frame {
    CGImageRef tile = glow_tile(_scale);
    if (!tile) return;
    CALayer *layer = [CALayer layer];
    CGFloat side = CGImageGetWidth(tile), margin = (side - 1) / 2;
    layer.frame = frame;
    layer.contents = (__bridge id)tile;
    layer.contentsScale = _scale;
    layer.contentsCenter = CGRectMake(margin / side, margin / side, 1 / side, 1 / side);
    [_glow addSublayer:layer];
    CGImageRelease(tile);
}

- (CGPoint)cursor {
    CGPoint point = NSEvent.mouseLocation, origin = self.window.frame.origin;
    return CGPointMake(point.x - origin.x, point.y - origin.y);
}

- (void)setCue:(int)cue {
    int before = _cue;
    if (before == cue) return;
    _cue = cue;
    BOOL still = reduce_motion();
    [CATransaction begin];
    [CATransaction setAnimationDuration:cue == CUE_ACTIVE ? 0.25 : 0.45];
    _glow.opacity = cue == CUE_OFF ? 0 : cue == CUE_HELD ? 0.5 : 1;
    [CATransaction commit];
    if (cue == CUE_ACTIVE && !still) {
        CABasicAnimation *breathe = [CABasicAnimation animationWithKeyPath:@"opacity"];
        breathe.fromValue = @1;
        breathe.toValue = @0.68;
        breathe.duration = 1.8;
        breathe.autoreverses = YES;
        breathe.repeatCount = HUGE_VALF;
        breathe.timingFunction =
            [CAMediaTimingFunction functionWithName:kCAMediaTimingFunctionEaseInEaseOut];
        // A slow fade over the whole display needs no more than this.
        if (@available(macOS 12.0, *)) {
            breathe.preferredFrameRateRange = CAFrameRateRangeMake(15, 30, 30);
        }
        for (CALayer *layer in _glow.sublayers) [layer addAnimation:breathe forKey:@"breathe"];
    } else {
        for (CALayer *layer in _glow.sublayers) [layer removeAnimationForKey:@"breathe"];
    }
    if (cue == CUE_OFF) {
        [self stop];
    } else {
        if (cue == CUE_ACTIVE) _yielded = NO;
        if (before == CUE_OFF) [self start];
        [self resume];
    }
    [self showPointer];
}

- (void)start {
    _at = self.cursor;
    _last = _moved = CACurrentMediaTime();
    _paused = NO;
    [self movePointer];
    if (@available(macOS 14.0, *)) {
        CADisplayLink *link = [self displayLinkWithTarget:self selector:@selector(tick)];
        [link addToRunLoop:NSRunLoop.mainRunLoop forMode:NSRunLoopCommonModes];
        _ticker = link;
    } else {
        NSTimer *timer = [NSTimer timerWithTimeInterval:1 / 60.
                                                 target:self
                                               selector:@selector(tick)
                                               userInfo:nil
                                                repeats:YES];
        [NSRunLoop.mainRunLoop addTimer:timer forMode:NSRunLoopCommonModes];
        _ticker = timer;
    }
    __weak DeskDiveStage *weak = self;
    // The monitor can miss a jump, and then nothing else would end the pause.
    _watch = [NSTimer timerWithTimeInterval:0.2
                                    repeats:YES
                                      block:^(__unused NSTimer *timer) {
                                          [weak watch];
                                      }];
    _watch.tolerance = 0.05;
    [NSRunLoop.mainRunLoop addTimer:_watch forMode:NSRunLoopCommonModes];
    NSEventMask mask = NSEventMaskMouseMoved | NSEventMaskLeftMouseDragged |
                       NSEventMaskRightMouseDragged | NSEventMaskOtherMouseDragged;
    _monitor = [NSEvent addGlobalMonitorForEventsMatchingMask:mask
                                                      handler:^(NSEvent *event) {
                                                          [weak moved:event.CGEvent];
                                                      }];
}

- (void)stop {
    [_ticker invalidate];
    _ticker = nil;
    [_watch invalidate];
    _watch = nil;
    if (_monitor) [NSEvent removeMonitor:_monitor];
    _monitor = nil;
}

// Frames are needed only while the pointer is on its way.
- (void)pause:(BOOL)paused {
    if (!_ticker || _paused == paused) return;
    _paused = paused;
    if (@available(macOS 14.0, *)) {
        ((CADisplayLink *)_ticker).paused = paused;
    } else {
        ((NSTimer *)_ticker).fireDate = paused ? NSDate.distantFuture : NSDate.date;
    }
}

- (void)resume {
    if (!_paused || _yielded) return;
    _last = _moved = CACurrentMediaTime();
    [self movePointer];
    [self pause:NO];
}

- (void)watch {
    if (!CGPointEqualToPoint(self.cursor, _at)) [self resume];
}

// The person's hand always wins. Any motion that is not the agent's brings the
// system cursor back until the agent moves again.
- (void)moved:(CGEventRef)event {
    if (!event) return;
    BOOL ours = CGEventGetIntegerValueField(event, kCGEventSourceUnixProcessID) == getpid() ||
                CGEventGetIntegerValueField(event, kCGEventSourceUserData) == _marker;
    if (_yielded == ours) {
        _yielded = !ours;
        if (ours) [self movePointer];
        [self showPointer];
    }
    if (ours) {
        [self resume];
    } else {
        // Hidden, and ready to set off from the person's last position.
        _at = self.cursor;
        [self pause:YES];
    }
}

- (void)showPointer {
    BOOL show = _cue != CUE_OFF && !_yielded;
    hide_system_cursor(show);
    [CATransaction begin];
    [CATransaction setAnimationDuration:0.16];
    _pointer.opacity = show ? 1 : 0;
    [CATransaction commit];
}

- (void)movePointer {
    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    _pointer.position = _at;
    [CATransaction commit];
}

// The driver posts about sixty positions a second, or one for a jump. Easing
// toward the real cursor turns both into one continuous movement.
- (void)tick {
    @autoreleasepool {
        CGPoint to = self.cursor;
        CFTimeInterval now = CACurrentMediaTime();
        CGFloat step = reduce_motion() ? 1 : 1 - exp(-(now - _last) / GLIDE);
        _last = now;
        CGFloat dx = to.x - _at.x, dy = to.y - _at.y;
        if (dx == 0 && dy == 0) {
            if (now - _moved > SETTLE) [self pause:YES];
            return;
        }
        _moved = now;
        _at = hypot(dx, dy) < 0.3 ? to : CGPointMake(_at.x + dx * step, _at.y + dy * step);
        [self movePointer];
    }
}

- (void)click:(CGPoint)point {
    if (_cue == CUE_OFF) return;
    // A jump can reach the monitor late or not at all. A click is proof enough.
    if (_yielded) {
        _yielded = NO;
        [self showPointer];
    }
    // The arrow is there before its ripple.
    _at = point;
    [self movePointer];
    [self resume];
    BOOL still = reduce_motion();
    CAShapeLayer *ripple = [CAShapeLayer layer];
    CGPathRef circle = CGPathCreateWithEllipseInRect(
        CGRectMake(-RIPPLE_RADIUS, -RIPPLE_RADIUS, 2 * RIPPLE_RADIUS, 2 * RIPPLE_RADIUS), NULL);
    ripple.path = circle;
    CGPathRelease(circle);
    ripple.fillColor = orange(0.22);
    ripple.strokeColor = orange(1);
    ripple.lineWidth = 2.5;
    ripple.contentsScale = _scale;
    ripple.position = point;
    ripple.opacity = 0;

    CABasicAnimation *grow = [CABasicAnimation animationWithKeyPath:@"transform.scale"];
    grow.fromValue = still ? @1 : @0.2;
    grow.toValue = @1;
    CABasicAnimation *fade = [CABasicAnimation animationWithKeyPath:@"opacity"];
    fade.fromValue = @1;
    fade.toValue = @0;
    CAAnimationGroup *group = [CAAnimationGroup animation];
    group.animations = @[ grow, fade ];
    group.duration = 0.55;
    group.timingFunction = [CAMediaTimingFunction functionWithName:kCAMediaTimingFunctionEaseOut];
    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    [CATransaction setCompletionBlock:^{
        [ripple removeFromSuperlayer];
    }];
    [self.layer addSublayer:ripple];
    [ripple addAnimation:group forKey:@"ripple"];
    if (!still) {
        CAKeyframeAnimation *press = [CAKeyframeAnimation animationWithKeyPath:@"transform.scale"];
        press.values = @[ @1.15, @0.92, @1.15 ];
        press.keyTimes = @[ @0, @0.35, @1 ];
        press.duration = 0.28;
        [_arrow addAnimation:press forKey:@"press"];
    }
    [CATransaction commit];
}
@end

void *deskdive_stage_new(CGRect frame, int64_t marker) {
    return (void *)CFBridgingRetain([[DeskDiveStage alloc] initWithFrame:frame marker:marker]);
}

void deskdive_stage_display(void *stage, CGRect frame) {
    [(__bridge DeskDiveStage *)stage addDisplay:frame];
}

void deskdive_stage_control(void *stage, int cue) {
    [(__bridge DeskDiveStage *)stage setCue:cue];
}

void deskdive_stage_click(void *stage, CGPoint point) {
    [(__bridge DeskDiveStage *)stage click:point];
}

void deskdive_stage_free(void *stage) {
    DeskDiveStage *view = CFBridgingRelease(stage);
    [view setCue:CUE_OFF];
}

// Returns how long it takes. The caller orders the window out afterwards.
double deskdive_window_fade(void *handle, double alpha) {
    NSWindow *window = (__bridge NSWindow *)handle;
    NSTimeInterval duration = reduce_motion() ? 0 : FADE;
    [NSAnimationContext
        runAnimationGroup:^(NSAnimationContext *context) {
            context.duration = duration;
            window.animator.alphaValue = alpha;
        }
        completionHandler:nil];
    return duration;
}

void deskdive_window_alpha(void *handle, double alpha) {
    NSWindow *window = (__bridge NSWindow *)handle;
    // An empty animation replaces one that is still running.
    [NSAnimationContext
        runAnimationGroup:^(NSAnimationContext *context) {
            context.duration = 0;
            window.animator.alphaValue = alpha;
        }
        completionHandler:nil];
    window.alphaValue = alpha;
}

// Autoreleased. Older systems get the material their own HUD windows use.
void *deskdive_glass_new(void) {
    NSColor *tint = [NSColor colorWithSRGBRed:0.07 green:0.07 blue:0.08 alpha:0.3];
    NSView *view = nil;
    // By name and key, so an SDK without the class still builds this file.
    Class glass = NSClassFromString(@"NSGlassEffectView");
    if (glass) {
        view = [[glass alloc] initWithFrame:NSZeroRect];
        [view setValue:tint forKey:@"tintColor"];
    } else {
        NSVisualEffectView *effect = [[NSVisualEffectView alloc] initWithFrame:NSZeroRect];
        effect.material = NSVisualEffectMaterialHUDWindow;
        effect.blendingMode = NSVisualEffectBlendingModeBehindWindow;
        effect.state = NSVisualEffectStateActive;
        effect.wantsLayer = YES;
        effect.layer.masksToBounds = YES;
        view = effect;
    }
    // The HUD's text is light whatever is behind it.
    view.appearance = [NSAppearance appearanceNamed:NSAppearanceNameDarkAqua];
    return (void *)CFAutorelease(CFBridgingRetain(view));
}

void deskdive_glass_place(void *glass, CGRect frame, double radius) {
    NSView *view = (__bridge NSView *)glass;
    view.frame = frame;
    if ([view isKindOfClass:NSVisualEffectView.class]) {
        view.layer.cornerRadius = radius;
    } else {
        [view setValue:@(radius) forKey:@"cornerRadius"];
    }
}

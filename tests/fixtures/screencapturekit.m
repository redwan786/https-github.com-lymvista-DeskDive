#import <Foundation/Foundation.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>

typedef void (^CaptureCompletion)(CGImageRef, NSError *);

enum {
    CaptureSuccess,
    CaptureLateImage,
    CaptureLateSignal,
    CaptureDisplayError,
    CaptureLateContent,
    CaptureConcurrent,
};

// Keep in sync with CaptureStats in screen.rs.
typedef struct {
    uint32_t lookups, starts, excluded[2], completed, late, failure, waitTimedOut;
} CaptureStats;

typedef struct {
    CaptureStats *stats;
    const CGImageRef *images;
    CaptureCompletion callbacks[2];
    dispatch_block_t afterWait;
    dispatch_time_t now;
    uint32_t scenario;
    uint32_t delivered;
} Fixture;

static _Thread_local Fixture *fixture;
static const dispatch_time_t start = NSEC_PER_SEC;
static const dispatch_time_t onTime = 2500 * NSEC_PER_MSEC;
static const dispatch_time_t late = 3500 * NSEC_PER_MSEC;

@interface FixtureDisplay : NSObject
@property uint32_t displayID;
@end
@implementation FixtureDisplay
@end

@interface FixtureWindow : NSObject
@property uint32_t windowID;
@end
@implementation FixtureWindow
@end

@interface FixtureContent : NSObject
@property NSArray<FixtureDisplay *> *displays;
@property NSArray<FixtureWindow *> *windows;
@end
@implementation FixtureContent
+ (void)getShareableContentExcludingDesktopWindows:(BOOL)exclude onScreenWindowsOnly:(BOOL)onScreen
    completionHandler:(void (^)(FixtureContent *, NSError *))handler {
    ++fixture->stats->lookups;
    fixture->now += 2 * NSEC_PER_SEC;
    FixtureContent *content = [FixtureContent new];
    FixtureDisplay *left = [FixtureDisplay new], *right = [FixtureDisplay new];
    left.displayID = 1;
    right.displayID = 2;
    content.displays = @[right, left];
    FixtureWindow *canvas = [FixtureWindow new], *pill = [FixtureWindow new];
    FixtureWindow *other = [FixtureWindow new];
    canvas.windowID = 1;
    pill.windowID = 2;
    other.windowID = 3;
    content.windows = @[pill, other, canvas];
    if (fixture->scenario == CaptureLateContent) {
        fixture->afterWait = ^{ handler(content, nil); };
    } else {
        handler(content, nil);
    }
}
@end

@interface FixtureFilter : NSObject
@property uint32_t display;
@end
@implementation FixtureFilter
- (instancetype)initWithDisplay:(FixtureDisplay *)display excludingWindows:(NSArray<FixtureWindow *> *)windows {
    if ((self = [super init])) {
        _display = display.displayID;
        uint32_t mask = 0;
        for (FixtureWindow *window in windows) mask |= 1U << (window.windowID - 1);
        fixture->stats->excluded[_display - 1] = mask;
    }
    return self;
}
@end

@interface FixtureConfiguration : NSObject
@property size_t width, height;
@property BOOL showsCursor;
@end
@implementation FixtureConfiguration
@end

@interface FixtureManager : NSObject
@end
@implementation FixtureManager
+ (void)captureImageWithFilter:(FixtureFilter *)filter configuration:(FixtureConfiguration *)config
    completionHandler:(CaptureCompletion)handler {
    ++fixture->stats->starts;
    size_t index = filter.display - 1;
    CGImageRef image = fixture->images[index];
    if (config.width != CGImageGetWidth(image) || config.height != CGImageGetHeight(image) || config.showsCursor) {
        handler(NULL, nil);
        return;
    }
    fixture->callbacks[index] = handler;
}
@end

static void deliver(size_t index) {
    CaptureCompletion callback = fixture->callbacks[index];
    if (!callback) return;
    fixture->callbacks[index] = nil;
    ++fixture->delivered;
    if (fixture->scenario == CaptureDisplayError && index == 1) {
        callback(NULL, [NSError errorWithDomain:@"fixture" code:42 userInfo:nil]);
    } else {
        callback(fixture->images[index], nil);
    }
}

static dispatch_time_t fixture_time(dispatch_time_t when, int64_t delta) {
    return (when == DISPATCH_TIME_NOW ? fixture->now : when) + delta;
}

static long fixture_signal(dispatch_semaphore_t done) {
    if (fixture->scenario == CaptureLateSignal) {
        fixture->afterWait = ^{ dispatch_semaphore_signal(done); };
        return 0;
    }
    return dispatch_semaphore_signal(done);
}

static void deliver_concurrently(void) {
    Fixture *state = fixture;
    dispatch_group_t group = dispatch_group_create();
    dispatch_group_t ready = dispatch_group_create();
    dispatch_group_enter(ready);
    dispatch_group_enter(ready);
    state->now = start + onTime;
    for (size_t i = 0; i < 2; ++i) {
        CaptureCompletion callback = state->callbacks[i];
        state->callbacks[i] = nil;
        ++state->delivered;
        dispatch_group_async(group, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{
            fixture = state;
            dispatch_group_leave(ready);
            dispatch_group_wait(ready, DISPATCH_TIME_FOREVER);
            callback(state->images[i], nil);
            fixture = NULL;
        });
    }
    dispatch_group_wait(group, DISPATCH_TIME_FOREVER);
}

// Both requests must be in flight. A fresh capture budget would admit the late image.
static long fixture_wait(dispatch_semaphore_t done, dispatch_time_t deadline) {
    if (dispatch_semaphore_wait(done, DISPATCH_TIME_NOW) == 0) return 0;
    if (fixture->callbacks[0] && fixture->callbacks[1]) {
        if (fixture->scenario == CaptureConcurrent) {
            deliver_concurrently();
            if (dispatch_semaphore_wait(done, DISPATCH_TIME_NOW) == 0) return 0;
        } else {
            bool forward = fixture->scenario == CaptureLateImage || fixture->scenario == CaptureDisplayError;
            for (size_t order = 0; order < 2; ++order) {
                size_t index = forward ? order : 1 - order;
                dispatch_time_t ready = start + (fixture->scenario == CaptureLateImage && index == 1 ? late : onTime);
                if (ready >= deadline) break;
                fixture->now = ready;
                deliver(index);
                if (dispatch_semaphore_wait(done, DISPATCH_TIME_NOW) == 0) return 0;
            }
        }
    }
    fixture->now = deadline;
    fixture->stats->waitTimedOut = 1;
    return 1;
}

// Compile the production bridge with scripted ScreenCaptureKit and a virtual clock.
#define SCDisplay FixtureDisplay
#define SCWindow FixtureWindow
#define SCShareableContent FixtureContent
#define SCContentFilter FixtureFilter
#define SCStreamConfiguration FixtureConfiguration
#define SCScreenshotManager FixtureManager
#define DDCaptureBatch DDFixtureCaptureBatch
#define dd_has_screenshots dd_fixture_has_screenshots
#define dd_screenshots dd_fixture_screenshots
#define dispatch_time fixture_time
#define dispatch_semaphore_wait fixture_wait
#define dispatch_semaphore_signal fixture_signal
#include "../../src/desktop/macos/screenshot.m"

int64_t dd_test_capture(DDScreenshot *screens, const CGImageRef *images, uint32_t canvas,
                        uint32_t pill, uint32_t scenario, CaptureStats *stats) {
    @autoreleasepool {
        *stats = (CaptureStats){0};
        Fixture state = {.stats = stats, .images = images, .now = start, .scenario = scenario};
        fixture = &state;
        int64_t status = dd_fixture_screenshots(screens, 2, canvas, pill, &stats->failure);
        stats->completed = state.delivered;
        // Deferred callbacks and signals can outlive the caller's wait.
        state.now = start + late;
        if (state.afterWait) {
            state.afterWait();
            ++stats->late;
        }
        deliver(0);
        deliver(1);
        stats->late += state.delivered - stats->completed;
        fixture = NULL;
        return status;
    }
}

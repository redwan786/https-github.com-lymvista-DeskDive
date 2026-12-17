#import <Cocoa/Cocoa.h>
#import <Security/Security.h>

extern bool dd_settings_apply(const char *, const char *, bool);
extern void dd_settings_closed(void);

static NSString *const service = @"DeskDive.HUD.Brain";
static NSURL *fileURL(void) {
    NSURL *home = [NSFileManager.defaultManager homeDirectoryForCurrentUser];
    return [home URLByAppendingPathComponent:@".config/deskdive/hud.json"];
}
static NSDictionary *readProfile(void) {
    NSData *data = [NSData dataWithContentsOfURL:fileURL()];
    if (!data) return [NSFileManager.defaultManager fileExistsAtPath:fileURL().path] ? nil : @{};
    NSDictionary *dict = [NSJSONSerialization JSONObjectWithData:data options:0 error:nil];
    if (![dict isKindOfClass:NSDictionary.class]) return nil;
    for (id k in dict) if (![dict[k] isKindOfClass:NSString.class]) return nil;
    for (NSString *field in @[@"provider", @"adapter", @"model", @"endpoint", @"keychain", @"monitor", @"language"]) {
        if (dict.count && !dict[field]) return nil;
    }
    return dict;
}
static NSString *json(NSDictionary *d) {
    NSData *data = [NSJSONSerialization dataWithJSONObject:d options:0 error:nil];
    return [[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding];
}
static NSMutableDictionary *query(NSDictionary *d) {
    NSString *account = [NSString stringWithFormat:@"%@|%@", d[@"provider"], d[@"endpoint"]];
    return [@{(__bridge id)kSecClass:(__bridge id)kSecClassGenericPassword,
              (__bridge id)kSecAttrService:service, (__bridge id)kSecAttrAccount:account} mutableCopy];
}
static NSString *lookup(NSDictionary *d) {
    if (![d[@"keychain"] isEqual:@"yes"]) return nil;
    NSMutableDictionary *q = query(d);
    q[(__bridge id)kSecReturnData] = @YES;
    CFTypeRef result = NULL;
    if (SecItemCopyMatching((__bridge CFDictionaryRef)q, &result) != errSecSuccess) return nil;
    return [[NSString alloc] initWithData:CFBridgingRelease(result) encoding:NSUTF8StringEncoding];
}
static BOOL writeKey(NSDictionary *d, NSString *key) {
    NSMutableDictionary *q = query(d);
    NSDictionary *attr = @{(__bridge id)kSecValueData:[key dataUsingEncoding:NSUTF8StringEncoding]};
    OSStatus result = SecItemUpdate((__bridge CFDictionaryRef)q, (__bridge CFDictionaryRef)attr);
    if (result == errSecItemNotFound) {
        [q addEntriesFromDictionary:attr];
        result = SecItemAdd((__bridge CFDictionaryRef)q, NULL);
    }
    return result == errSecSuccess;
}

bool dd_settings_restore(void) {
    @autoreleasepool {
        NSDictionary *d = readProfile();
        if (!d.count) return d != nil;
        NSString *key = lookup(d);
        if ([d[@"keychain"] isEqual:@"yes"] && !key.length) return false;
        return dd_settings_apply(json(d).UTF8String, key.UTF8String, true);
    }
}

// Presets use fixed endpoints. Only Custom accepts a user-supplied origin.
static NSArray *providers(void) {
    return @[
        @[@"Default", @"", @"", @[]],
        @[@"Ollama", @"ollama", @"http://127.0.0.1:11434", @[]],
        @[@"OpenAI", @"openai-compat", @"https://api.openai.com/v1", @[@"gpt-4o-mini",@"gpt-4o"]],
        @[@"Gemini", @"openai-compat", @"https://generativelanguage.googleapis.com/v1beta/openai", @[@"gemini-2.5-flash",@"gemini-2.5-pro"]],
        @[@"DeepSeek", @"deepseek-chat", @"https://api.deepseek.com", @[@"deepseek-chat"]],
        @[@"Anthropic", @"anthropic", @"https://api.anthropic.com/v1", @[@"claude-sonnet-4-5"]],
        @[@"Custom · OpenAI compatible", @"openai-compat", @"", @[]]
    ];
}
// This accessory process has no Edit menu. Route standard shortcuts to
// AppKit's field editor, which enforces secure-field copy restrictions.
@interface DDSettingsPanel : NSPanel
@end
@implementation DDSettingsPanel
- (BOOL)performKeyEquivalent:(NSEvent *)event {
    if ((event.modifierFlags & NSEventModifierFlagDeviceIndependentFlagsMask) == NSEventModifierFlagCommand) {
        NSString *action = @{@"a":@"selectAll:", @"v":@"paste:", @"c":@"copy:", @"x":@"cut:"}[event.charactersIgnoringModifiers ?: @""];
        if (action && [self.firstResponder tryToPerform:NSSelectorFromString(action) with:self]) return YES;
    }
    return [super performKeyEquivalent:event];
}
@end

@interface DDSettings : NSObject <NSWindowDelegate, NSURLSessionTaskDelegate, NSTextFieldDelegate>
@property(strong) NSPanel *panel;
@property(strong) NSPopUpButton *provider, *display, *language;
@property(strong) NSComboBox *model;
@property(strong) NSTextField *endpoint, *feedback, *privacy;
@property(strong) NSSecureTextField *key;
@property(strong) NSButton *test;
@property(strong) NSDictionary *saved;
@property(strong) NSURLSessionDataTask *task;
@end
static DDSettings *controller;
@implementation DDSettings
- (void)add:(NSView *)v x:(CGFloat)x y:(CGFloat)y w:(CGFloat)w h:(CGFloat)h {
    v.frame = NSMakeRect(x,y,w,h);
    [self.panel.contentView addSubview:v];
}
- (NSTextField *)label:(NSString *)text y:(CGFloat)y {
    NSTextField *v = [NSTextField labelWithString:text];
    [self add:v x:26 y:y w:488 h:20];
    return v;
}
- (void)row:(NSString *)text field:(NSControl *)v y:(CGFloat)y {
    NSTextField *label = [self label:text y:y+2];
    label.frame = NSMakeRect(26,y+2,120,20);
    v.accessibilityLabel = text;
    [self add:v x:155 y:y w:355 h:26];
}
- (void)show {
    if (self.panel.visible) { [self.panel makeKeyAndOrderFront:nil]; return; }
    self.saved = readProfile();
    self.panel = [[DDSettingsPanel alloc] initWithContentRect:NSMakeRect(0,0,540,526)
        styleMask:NSWindowStyleMaskTitled|NSWindowStyleMaskClosable backing:NSBackingStoreBuffered defer:NO];
    self.panel.title = @"DeskDive Settings";
    self.panel.delegate = self;
    self.panel.releasedWhenClosed = NO;
    self.panel.hidesOnDeactivate = NO;
    self.panel.level = NSFloatingWindowLevel;
    self.panel.collectionBehavior = NSWindowCollectionBehaviorMoveToActiveSpace |
        NSWindowCollectionBehaviorFullScreenAuxiliary;
    NSTextField *title = [self label:@"Command bar" y:476];
    title.font = [NSFont systemFontOfSize:19 weight:NSFontWeightSemibold];
    title.frame = NSMakeRect(26,471,480,30);
    [self label:@"Choose which model handles requests typed into DeskDive." y:450].textColor = NSColor.secondaryLabelColor;
    self.provider = [NSPopUpButton new];
    for (NSArray *p in providers()) [self.provider addItemWithTitle:p[0]];
    if (self.saved[@"provider"]) [self.provider selectItemWithTitle:self.saved[@"provider"]];
    if (self.provider.indexOfSelectedItem < 0) [self.provider selectItemAtIndex:0];
    self.provider.target = self;
    self.provider.action = @selector(changed:);
    [self row:@"Brain provider" field:self.provider y:403];
    self.model = [NSComboBox new];
    self.model.completes = YES;
    self.model.placeholderString = @"Enter model ID or test connection";
    [self row:@"Model" field:self.model y:360];
    self.endpoint = [NSTextField new];
    self.endpoint.placeholderString = @"https://host.example/v1";
    self.endpoint.delegate = self;
    [self row:@"Endpoint" field:self.endpoint y:317];
    self.key = [NSSecureTextField new];
    self.key.delegate = self;
    [self row:@"API key" field:self.key y:274];
    self.display = [NSPopUpButton new];
    [self.display addItemWithTitle:@"All displays"];
    self.display.lastItem.representedObject = @"";
    for (NSScreen *s in NSScreen.screens) {
        NSNumber *num = s.deviceDescription[@"NSScreenNumber"];
        NSString *name = [NSString stringWithFormat:@"%@ · ID %@",s.localizedName,num];
        [self.display addItemWithTitle:name];
        self.display.lastItem.representedObject = num.stringValue;
        if ([self.saved[@"monitor"] isEqual:num.stringValue]) [self.display selectItem:self.display.lastItem];
    }
    if ([self.saved[@"monitor"] length] && !self.display.indexOfSelectedItem) {
        [self.display addItemWithTitle:@"Disconnected · select a display"];
        self.display.lastItem.representedObject = self.saved[@"monitor"];
        [self.display selectItem:self.display.lastItem];
    }
    [self row:@"Screen capture" field:self.display y:231];
    self.language = [NSPopUpButton new];
    [self.language addItemsWithTitles:@[@"Automatic",@"Português",@"English"]];
    [self.language selectItemAtIndex:[self.saved[@"language"] isEqual:@"pt"] ? 1 :
        [self.saved[@"language"] isEqual:@"en"] ? 2 : 0];
    [self row:@"Reply language" field:self.language y:188];
    self.privacy = [NSTextField wrappingLabelWithString:@""];
    self.privacy.textColor = NSColor.secondaryLabelColor;
    [self add:self.privacy x:26 y:118 w:488 h:54];
    self.feedback = [self label:@"" y:85];
    self.feedback.font = [NSFont systemFontOfSize:12 weight:NSFontWeightMedium];
    self.feedback.lineBreakMode = NSLineBreakByTruncatingTail;
    self.test = [NSButton buttonWithTitle:@"Test Connection" target:self action:@selector(check:)];
    [self add:self.test x:20 y:23 w:153 h:34];
    NSButton *cancel = [NSButton buttonWithTitle:@"Cancel" target:self action:@selector(cancel:)];
    cancel.keyEquivalent = @"\e";
    [self add:cancel x:302 y:23 w:104 h:34];
    NSButton *save = [NSButton buttonWithTitle:@"Save" target:self action:@selector(save:)];
    save.keyEquivalent = @"\r";
    [self add:save x:408 y:23 w:108 h:34];
    [self changed:nil];
    if (!self.saved) [self message:@"Cannot load profile. Save to replace the invalid file." error:YES];
    [self.panel center];
    [NSApp activateIgnoringOtherApps:YES];
    [self.panel makeKeyAndOrderFront:nil];
}
- (void)cancel:(id)sender { [self.panel close]; }
- (void)windowWillClose:(NSNotification *)notification {
    [self.task cancel];
    self.task = nil;
    self.key.stringValue = @"";
    dd_settings_closed();
}
- (void)message:(NSString *)message error:(BOOL)error {
    self.feedback.stringValue = message;
    self.feedback.toolTip = message;
    self.feedback.textColor = error ? NSColor.systemRedColor : NSColor.systemGreenColor;
}
- (void)resetTest {
    [self.task cancel];
    self.task = nil;
    self.feedback.stringValue = @"";
    self.test.enabled = self.provider.indexOfSelectedItem > 0;
}
- (void)controlTextDidChange:(NSNotification *)notification {
    [self resetTest];
    if (notification.object == self.endpoint) {
        self.key.stringValue = @"";
        self.key.placeholderString = @"Optional · saved in Keychain";
    }
}
- (void)changed:(id)sender {
    [self resetTest];
    NSInteger i = self.provider.indexOfSelectedItem;
    NSArray *p = providers()[i];
    BOOL same = [p[0] isEqual:self.saved[@"provider"]];
    self.model.enabled = self.display.enabled = self.language.enabled = i != 0;
    self.endpoint.enabled = i != 0;
    self.endpoint.editable = i == 6;
    self.endpoint.stringValue = same && i == 6 ? self.saved[@"endpoint"] : p[2];
    [self.model removeAllItems];
    [self.model addItemsWithObjectValues:p[3]];
    self.model.stringValue = same ? self.saved[@"model"] : [p[3] firstObject] ?: @"";
    self.key.stringValue = @"";
    self.key.enabled = i > 1;
    self.key.placeholderString = same && [self.saved[@"keychain"] isEqual:@"yes"] ?
        @"Saved in Keychain · type to replace" : i <= 1 ? @"Not required" :
        i == 6 ? @"Optional · saved in Keychain" : @"Saved in macOS Keychain";
    self.privacy.stringValue = i == 0 ?
        @"Use the launch configuration. Without a Brain, the command bar will guide you here. Codex MCP tools remain available." :
        @"This provider receives your typed commands and screenshots of the selected display(s). Test Connection only requests the model list. Save applies to the next command.";
}
- (NSDictionary *)profile {
    NSArray *p = providers()[self.provider.indexOfSelectedItem];
    NSString *endpoint = self.endpoint.stringValue;
    while ([endpoint hasSuffix:@"/"]) endpoint = [endpoint substringToIndex:endpoint.length-1];
    NSURLComponents *url = [NSURLComponents componentsWithString:endpoint];
    BOOL local = [@[@"localhost",@"127.0.0.1",@"[::1]"] containsObject:url.host ?: @""];
    if (!url.host.length || url.user || url.password || url.query || url.fragment ||
        !([url.scheme isEqual:@"https"] || (local && [url.scheme isEqual:@"http"]))) {
        [self message:@"Use HTTPS or a local HTTP address without credentials." error:YES];
        return nil;
    }
    BOOL stored = [p[0] isEqual:self.saved[@"provider"]] && [endpoint isEqual:self.saved[@"endpoint"]]
        && [self.saved[@"keychain"] isEqual:@"yes"];
    return @{@"provider":p[0],@"adapter":p[1],@"endpoint":endpoint,
        @"model":[self.model.stringValue stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet],
        @"keychain":(stored || self.key.stringValue.length) ? @"yes" : @"no",
        @"monitor":self.display.selectedItem.representedObject ?: @"",
        @"language":@[@"",@"pt",@"en"][self.language.indexOfSelectedItem]};
}
- (NSString *)credential:(NSDictionary *)d {
    if ([self.key.stringValue rangeOfCharacterFromSet:NSCharacterSet.whitespaceAndNewlineCharacterSet].location != NSNotFound) {
        [self message:@"The API key contains spaces or line breaks." error:YES];
        return nil;
    }
    NSString *key = self.key.stringValue.length ? self.key.stringValue : lookup(d);
    if (key.length) return key;
    if ([d[@"keychain"] isEqual:@"yes"] || (self.provider.indexOfSelectedItem > 1 && self.provider.indexOfSelectedItem != 6)) {
        [self message:@"Enter an API key for this provider." error:YES];
        return nil;
    }
    return @"";
}
- (void)save:(id)sender {
    NSDictionary *d = self.provider.indexOfSelectedItem ? [self profile] : @{};
    if (!d) return;
    NSString *key = nil;
    if (d.count) {
        if (![d[@"model"] length]) { [self message:@"Choose or enter a model ID." error:YES]; return; }
        key = [self credential:d];
        if (!key) return;
        if (!dd_settings_apply(json(d).UTF8String,key.length ? key.UTF8String : NULL,false)) {
            [self message:@"Check the model, endpoint and key format." error:YES]; return;
        }
        if (self.key.stringValue.length && !writeKey(d,key)) {
            [self message:@"Keychain did not save the API key." error:YES]; return;
        }
    }
    NSURL *file = fileURL();
    if (![NSFileManager.defaultManager createDirectoryAtURL:file.URLByDeletingLastPathComponent
        withIntermediateDirectories:YES attributes:@{NSFilePosixPermissions:@0700} error:nil] ||
        ![json(d) writeToURL:file atomically:YES encoding:NSUTF8StringEncoding error:nil]) {
        [self message:@"Cannot save ~/.config/deskdive/hud.json." error:YES]; return;
    }
    if (!dd_settings_apply(d.count ? json(d).UTF8String : NULL,key.length ? key.UTF8String : NULL,true)) {
        [self message:@"Could not activate this model." error:YES]; return;
    }
    [self.panel close];
}
- (void)URLSession:(NSURLSession *)session task:(NSURLSessionTask *)task
 willPerformHTTPRedirection:(NSHTTPURLResponse *)response newRequest:(NSURLRequest *)request
 completionHandler:(void (^)(NSURLRequest *))completionHandler {
    completionHandler(nil);
}
- (void)check:(id)sender {
    NSDictionary *d = [self profile];
    if (!d) return;
    NSString *key = [self credential:d];
    if (!key) return;
    BOOL ollama = [d[@"adapter"] isEqual:@"ollama"];
    BOOL anthropic = [d[@"adapter"] isEqual:@"anthropic"];
    NSURL *url = [NSURL URLWithString:[d[@"endpoint"] stringByAppendingString:ollama ? @"/api/tags" : @"/models"]];
    if (!url) { [self message:@"Invalid URL." error:YES]; return; }
    NSMutableURLRequest *r = [NSMutableURLRequest requestWithURL:url];
    r.timeoutInterval = 8;
    if (anthropic) {
        [r setValue:@"2023-06-01" forHTTPHeaderField:@"anthropic-version"];
        [r setValue:key forHTTPHeaderField:@"x-api-key"];
    } else if (key.length) {
        [r setValue:[@"Bearer " stringByAppendingString:key] forHTTPHeaderField:@"Authorization"];
    }
    self.test.enabled = NO;
    [self message:@"Checking model list…" error:NO];
    NSURLSession *session = [NSURLSession sessionWithConfiguration:NSURLSessionConfiguration.ephemeralSessionConfiguration delegate:self delegateQueue:NSOperationQueue.mainQueue];
    __block __weak NSURLSessionDataTask *sent;
    self.task = [session dataTaskWithRequest:r completionHandler:^(NSData *data, NSURLResponse *reply, NSError *error) {
        if (!sent || sent != self.task) return;
        self.task = nil;
        self.test.enabled = YES;
        NSInteger status = [(NSHTTPURLResponse *)reply statusCode];
        if (error || status != 200) {
            [self message:error ? @"Could not connect. Check the server address." :
                [NSString stringWithFormat:@"Model list unavailable (HTTP %ld). Check the key and endpoint.",(long)status] error:YES];
            return;
        }
        id obj = data ? [NSJSONSerialization JSONObjectWithData:data options:0 error:nil] : nil;
        id rows = [obj isKindOfClass:NSDictionary.class] ? obj[ollama ? @"models" : @"data"] : nil;
        if (![rows isKindOfClass:NSArray.class]) { [self message:@"Unexpected model list." error:YES]; return; }
        NSString *current = self.model.stringValue;
        [self.model removeAllItems];
        for (id row in rows) {
            if (![row isKindOfClass:NSDictionary.class]) continue;
            id name = row[ollama ? @"name" : @"id"];
            if ([name isKindOfClass:NSString.class] && [name length]) [self.model addItemWithObjectValue:name];
        }
        self.model.stringValue = current.length ? current : [self.model.objectValues firstObject] ?: @"";
        [self message:[NSString stringWithFormat:@"Connected · %ld %@ listed",(long)self.model.numberOfItems, self.model.numberOfItems == 1 ? @"model" : @"models"] error:NO];
    }];
    sent = self.task;
    [self.task resume];
    [session finishTasksAndInvalidate];
}
@end

void dd_settings_show(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        if (!controller) controller = [DDSettings new];
        [controller show];
    });
}

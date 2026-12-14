#import <Foundation/Foundation.h>
#import <ImageIO/ImageIO.h>
#import <Vision/Vision.h>
#include <stdlib.h>
#include <string.h>

static char *reply(NSDictionary *object) {
    NSData *json = [NSJSONSerialization dataWithJSONObject:object options:0 error:nil];
    if (!json) return NULL;
    NSString *string = [[NSString alloc] initWithData:json encoding:NSUTF8StringEncoding];
    return strdup(string.UTF8String);
}

char *hm_vision_read(const uint8_t *bytes, size_t length,
                     uint32_t x, uint32_t y, uint32_t width, uint32_t height) {
    @autoreleasepool { @try {
        if (@available(macOS 10.15, *)) {
            NSData *data = [NSData dataWithBytesNoCopy:(void *)bytes length:length freeWhenDone:NO];
            CGImageSourceRef source = CGImageSourceCreateWithData((__bridge CFDataRef)data, NULL);
            CGImageRef full = source ? CGImageSourceCreateImageAtIndex(source, 0, NULL) : NULL;
            if (source) CFRelease(source);
            if (!full) return reply(@{@"error": @"无法解码截图"});
            CGImageRef area = CGImageCreateWithImageInRect(full, CGRectMake(x, y, width, height));
            CGImageRelease(full);
            if (!area) return reply(@{@"error": @"无法裁切识别区域"});
            VNImageRequestHandler *handler = [[VNImageRequestHandler alloc] initWithCGImage:area options:@{}];
            CGImageRelease(area);
            VNRecognizeTextRequest *request = [[VNRecognizeTextRequest alloc] init];
            request.recognitionLevel = VNRequestTextRecognitionLevelAccurate;
            request.recognitionLanguages = @[@"zh-Hans", @"en-US"];
            // 原样核对输入框、类名和片名，避免词典替换应用实际显示的字。
            request.usesLanguageCorrection = NO;
            NSError *error = nil;
            if (![handler performRequests:@[request] error:&error])
                return reply(@{@"error": error.localizedDescription ?: @"文字识别失败"});
            NSMutableArray *lines = [NSMutableArray array];
            for (VNRecognizedTextObservation *row in request.results) {
                VNRecognizedText *text = [row topCandidates:1].firstObject;
                if (!text) continue;
                CGRect b = row.boundingBox;
                // Vision 以左下角为原点。传回裁切区域内的左上、右下比例。
                [lines addObject:@{@"text":text.string, @"confidence":@(text.confidence),
                    @"bounds":@[@(CGRectGetMinX(b)), @(1-CGRectGetMaxY(b)),
                                @(CGRectGetMaxX(b)), @(1-CGRectGetMinY(b))]}];
            }
            return reply(@{@"lines":lines});
        }
        return reply(@{@"error": @"此 macOS 版本不支持 Vision 文字识别"});
    } @catch (NSException *exception) {
        return reply(@{@"error":exception.reason ?: @"文字识别失败"});
    } }
}

void hm_vision_free(char *result) { free(result); }

#import <Foundation/Foundation.h>
#include "quartz_keyboard_report.hpp"
#include <cassert>
#include <iterator>

extern "C" void check_quartz_reports(const void *bytes, size_t length) {
    using namespace tb::hid;
    struct Expected {
        KeyUpdate change;
        std::uint8_t modifiers;
        std::uint16_t usage; // zero for an empty key array
    };
    constexpr Expected expected[] = {
        {KeyUpdate::unchanged, 0, 0},     // orphan A repeat
        {KeyUpdate::changed, 0, 4},       // A down
        {KeyUpdate::unchanged, 0, 4},     // duplicate down
        {KeyUpdate::unchanged, 0, 4},     // system repeat
        {KeyUpdate::changed, 0, 0},       // A up
        {KeyUpdate::unchanged, 0, 0},     // duplicate up
        {KeyUpdate::changed, 0x02, 0},    // left Shift
        {KeyUpdate::ambiguous_modifiers, 0x02, 0}, // aggregate Shift only
        {KeyUpdate::changed, 0x22, 0},    // left and right Shift
        {KeyUpdate::changed, 0x20, 0},    // only right Shift remains
        {KeyUpdate::changed, 0x20, 0x1e}, // 1 down with Shift
        {KeyUpdate::changed, 0x20, 0},    // 1 up
        {KeyUpdate::changed, 0x22, 0},    // both Shifts again
        {KeyUpdate::changed, 0, 0},       // clear both from one snapshot
        {KeyUpdate::unsupported, 0, 0},   // Caps latch on
        {KeyUpdate::unsupported, 0, 0},   // Caps latch off
        {KeyUpdate::unsupported, 0, 0},   // Fn
    };

    NSData *data = [NSData dataWithBytes:bytes length:length];
    NSArray *rows = [NSJSONSerialization JSONObjectWithData:data options:0 error:nil];
    assert([rows isKindOfClass:[NSArray class]] && rows.count == std::size(expected));
    KeyboardReport keyboard(KeyboardType::ansi);
    for (NSUInteger i = 0; i < rows.count; ++i) {
        NSDictionary *row = rows[i];
        assert([row[@"type"] isEqual:@"key"]);
        for (NSString *field in @[@"code", @"t", @"flags", @"repeat", @"keyboard"]) {
            assert([row[field] isKindOfClass:[NSNumber class]]);
        }
        assert([row[@"keyboard"] intValue] == 40);
        const auto change = update_from_quartz(keyboard, [row[@"code"] unsignedShortValue],
            static_cast<CGEventType>([row[@"t"] unsignedIntValue]),
            [row[@"flags"] unsignedLongLongValue], [row[@"repeat"] boolValue]);
        const auto& want = expected[i];
        const auto& report = keyboard.report();
        assert(change == want.change && report.modifiers.get_raw_value() == want.modifiers);
        assert(report.keys.count() == (want.usage ? 1u : 0u));
        assert(!want.usage || report.keys.exists(want.usage));
    }
}

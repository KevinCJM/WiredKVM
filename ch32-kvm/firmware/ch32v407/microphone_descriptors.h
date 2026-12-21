#ifndef WK407_MICROPHONE_DESCRIPTORS_H
#define WK407_MICROPHONE_DESCRIPTORS_H
/* USB Audio 2.0, fixed 48 kHz mono signed PCM, 16-bit little endian. The
 * 1 ms service interval is encoded as 4 at HS, 1 at FS. String 7 names
 * the audio function, preserving both existing device product strings. */
#define WK_MIC_SOURCE_DESC(packet) \
    9,4,5,0,1,255,0x57,1,0, 7,5,6,2,LO(packet),HI(packet),0
#define WK_MIC_FILES_DESC(packet) \
    9,4,7,0,2,255,0x57,2,0, 7,5,5,2,LO(packet),HI(packet),0, 7,5,0x85,2,LO(packet),HI(packet),0
#define WK_MIC_AUDIO_DESC(interval) \
    8,11,3,2,1,0,0x20,7, \
    9,4,3,0,0,1,1,0x20,7, \
    9,0x24,1,0,2,3,46,0,0, \
    8,0x24,10,0x10,5,1,0,0, \
    17,0x24,2,1,1,2,0,0x10,1,4,0,0,0,0,0,0,7, \
    12,0x24,3,2,1,1,0,1,0x10,0,0,7, \
    9,4,4,0,0,1,2,0x20,0, \
    9,4,4,1,1,1,2,0x20,0, \
    16,0x24,1,2,0,1,1,0,0,0,1,4,0,0,0,0, \
    6,0x24,2,1,2,16, \
    7,5,0x84,0x0d,96,0,interval, \
    8,0x25,1,0,0,0,0,0
#endif

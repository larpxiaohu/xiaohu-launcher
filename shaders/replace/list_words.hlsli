#ifndef XIAOHU_LIST_WORDS_INCLUDED
#define XIAOHU_LIST_WORDS_INCLUDED

// The user data and the table lists of a replacement, in the two forms the build makes (README,
// "Builds with list words"). A source names both through
//     XIAOHU_USER_DATA(ud, rows)        instead of cbuffer UserData : register(b0, space0) { uint4 ud[rows]; };
//     XIAOHU_TABLE_LISTS(table_lists)   instead of ByteAddressBuffer table_lists : register(t252, space1);
// and reads them as before. The ordinary build sees those two declarations and nothing else. A read at a place
// the program works out from memory goes through XIAOHU_COMPUTED(table_lists).
//
// With XIAOHU_LIST_WORDS (the build makes the defines from `<hash>.<stage>.words`) the word of a view's
// slot comes from the root constants, where the host put it, and not from the list in memory: one
// dependent read less ahead of the view. Nothing changes at the places that read:
// - `ud` gives a mark in the place of each view table's offset. Marks are constants, so the compiler
//   itself works out which entry a read wants.
// - `table_lists` knows the place of each word by that constant and gives the root constant. The compiler
//   leaves one read and drops the rest. An entry without a word, and one picked by a number the program
//   computes, is read from the list as before: the mark is taken off and the table's offset put on.
// A row of root constants a graphics program reads has the host's zero added (XIAOHU_WORD_ZERO, the dword
// that holds it): NVIDIA's driver can give the constants of an older draw for a row it knows.
#ifndef XIAOHU_LIST_WORDS
#define XIAOHU_USER_DATA(name, rows) cbuffer UserData : register(b0, space0) { uint4 name[rows]; };
#define XIAOHU_TABLE_LISTS(name) ByteAddressBuffer name : register(t252, space1);
#define XIAOHU_COMPUTED(name) name
#else

// XIAOHU_LIST_WORDS       rows of root constants
// XIAOHU_WORD_TABLES      T(index, table) for each view table: the dword that holds its offset
// XIAOHU_WORD_LIST        W(index, table, entry) for each word
// XIAOHU_WORD_ZERO        the dword of the host's zero (graphics programs only)
cbuffer UserData : register(b0, space0) { uint4 xw_user[XIAOHU_LIST_WORDS]; };
ByteAddressBuffer xw_lists : register(t252, space1);

#ifdef XIAOHU_WORD_ZERO
#define XW_ROW(row) ((row) + xw_user[XIAOHU_WORD_ZERO / 4u][XIAOHU_WORD_ZERO % 4u])
#else
#define XW_ROW(row) (row)
#endif
#define XW_DWORD(index) xw_user[XW_ROW(index / 4u)][index % 4u]
// A table's mark lies far above every offset, on the 32 bytes of a descriptor.
#define XW_MARK(table) (0x10000000u * (table + 1u))
// The byte in the lists a source asks for: ((offset + 32 * entry) >> 5) << 2.
#define XW_ASKED(table) (XW_MARK(table) >> 3u)
#define XW_SPAN 0x02000000u

struct XwUserData
{
    uint unused;
    uint4 operator[](uint row)
    {
        uint4 v = xw_user[XW_ROW(row)];
#ifdef XIAOHU_WORD_ZERO
        // (added already)
        if (row == XIAOHU_WORD_ZERO / 4u) v[XIAOHU_WORD_ZERO % 4u] = 0u;
#endif
#define T(index, table) if (row == index / 4u) v[index % 4u] = XW_MARK(table);
        XIAOHU_WORD_TABLES
#undef T
        return v;
    }
};

struct XwLists
{
    uint unused;
    static uint place(uint asked)
    {
#ifdef XIAOHU_WORD_PROBE
        // (scripts/list_words.py reads the marks out of the compiled program)
        return asked;
#else
        uint at = asked;
#define T(index, table) at = select(asked - XW_ASKED(table) < XW_SPAN, asked - XW_ASKED(table) + (XW_DWORD(index) >> 3u), at);
        XIAOHU_WORD_TABLES
#undef T
        return at;
#endif
    }
    uint word(uint asked, uint listed)
    {
        uint v = listed;
#ifndef XIAOHU_WORD_PROBE
#define W(index, table, entry) v = select(asked == XW_ASKED(table) + 4u * entry, XW_DWORD(index), v);
        XIAOHU_WORD_LIST
#undef W
#endif
        return v;
    }
    uint Load(uint asked) { return word(asked, xw_lists.Load(place(asked))); }
    // (`Load<uint>`, as some sources spell it: a word of a list is nothing else)
    template<typename U> U Load(uint asked) { return (U)word(asked, xw_lists.Load(place(asked))); }
    uint2 Load2(uint asked)
    {
        uint2 v = xw_lists.Load2(place(asked));
        return uint2(word(asked, v.x), word(asked + 4u, v.y));
    }
    uint3 Load3(uint asked)
    {
        uint3 v = xw_lists.Load3(place(asked));
        return uint3(word(asked, v.x), word(asked + 4u, v.y), word(asked + 8u, v.z));
    }
    uint4 Load4(uint asked)
    {
        uint4 v = xw_lists.Load4(place(asked));
        return uint4(word(asked, v.x), word(asked + 4u, v.y), word(asked + 8u, v.z), word(asked + 12u, v.w));
    }
};

// The lists for a read at a place the compiler cannot know: the word would be looked for among all of them.
struct XwComputedLists
{
    uint unused;
    uint Load(uint asked) { return xw_lists.Load(XwLists::place(asked)); }
    uint2 Load2(uint asked) { return xw_lists.Load2(XwLists::place(asked)); }
    uint3 Load3(uint asked) { return xw_lists.Load3(XwLists::place(asked)); }
    uint4 Load4(uint asked) { return xw_lists.Load4(XwLists::place(asked)); }
};

#define XIAOHU_USER_DATA(name, rows) static XwUserData name;
#define XIAOHU_TABLE_LISTS(name) static XwLists name; static XwComputedLists name##_computed;
#define XIAOHU_COMPUTED(name) name##_computed
#endif

#endif

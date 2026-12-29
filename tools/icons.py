import re,os
D='../ext/ic/package/icons/'
names={'add':'ADD','dismiss':'CLOSE','maximize':'MAXIMIZE','square_multiple':'RESTORE','subtract':'MINIMIZE','arrow_left':'BACK','arrow_right':'FORWARD','arrow_up':'UP','arrow_sync':'REFRESH','search':'SEARCH','folder':'FOLDER','folder_open':'FOLDER_OPEN','folder_add':'NEW_FOLDER','folder_zip':'COMPRESS','archive':'ARCHIVE','arrow_export_up':'EXPORT','folder_arrow_right':'EXTRACT','shield_checkmark':'TEST','rename':'RENAME','delete':'DELETE','copy':'COPY','more_horizontal':'MORE','settings':'SETTINGS','panel_right':'PREVIEW','chevron_right':'CHEVRON_RIGHT','chevron_down':'CHEVRON_DOWN','chevron_up':'CHEVRON_UP','lock_closed':'LOCK','document':'DOCUMENT','hard_drive':'DRIVE','desktop':'DESKTOP','home':'HOME','arrow_download':'DOWNLOADS','eye':'EYE','eye_off':'EYE_OFF','image':'IMAGE','info':'INFO','number_symbol_square':'HASH','checkmark':'CHECK','checkmark_circle':'DONE','warning':'WARNING','error_circle':'ERROR','question_circle':'QUESTION','open':'OPEN','document_add':'ADD_FILES','desktop_tower':'COMPUTER','clipboard_paste':'PASTE','cut':'CUT','select_all_on':'SELECT_ALL','link':'LINK'}
out=['//! Icons from Microsoft\'s Fluent UI System Icons (MIT license), 20 px regular.','//! Written by tools/icons.py; the paths are drawn as vectors at any size.','','pub type Icon = &\'static str;','']
for n,c in names.items():
    s=open(D+n+'_20_regular.svg').read()
    p=re.findall(r'<path[^>]* d="([^"]+)"|<path d="([^"]+)"',s)
    d=' '.join(a or b for a,b in p)
    assert d and 'transform' not in s and '<circle' not in s,n
    out.append(f'pub const {c}: Icon = "{d}";')
open('./src/ui/icons.rs','w').write('\n'.join(out)+'\n')
